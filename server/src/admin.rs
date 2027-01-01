use rand::Rng;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const ADMIN_COOKIE_NAME: &str = "couchdeck_admin";
const SESSION_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(30);
const MAX_FAILED_ATTEMPTS: usize = 5;

#[derive(Debug, Clone)]
struct SaltedSha256 {
    salt: String,
    digest: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginError {
    NotConfigured,
    RateLimited,
    InvalidPassword,
}

/// Master-password authentication and in-memory session store for the browser
/// Admin control portal (`/` and `/admin`).
pub struct AdminAuth {
    credential: Option<SaltedSha256>,
    sessions: Mutex<HashMap<String, Instant>>,
    failed_attempts: Mutex<VecDeque<Instant>>,
}

impl AdminAuth {
    /// Builds `AdminAuth` from optional `--admin-password-hash` (`sha256:<salt>:<hex>`)
    /// or plaintext `--admin-password`. Hash takes precedence when both are provided.
    pub fn from_config(
        password_hash: Option<&str>,
        plaintext_password: Option<&str>,
    ) -> Result<Self, String> {
        let credential = if let Some(hash_str) = password_hash.filter(|s| !s.trim().is_empty()) {
            Some(parse_salted_sha256(hash_str.trim())?)
        } else if let Some(plain) = plaintext_password.filter(|s| !s.is_empty()) {
            let salt = random_hex(16);
            let digest = salted_digest(&salt, plain);
            Some(SaltedSha256 { salt, digest })
        } else {
            None
        };

        Ok(Self {
            credential,
            sessions: Mutex::new(HashMap::new()),
            failed_attempts: Mutex::new(VecDeque::new()),
        })
    }

    pub fn is_configured(&self) -> bool {
        self.credential.is_some()
    }

    /// Verifies the submitted password with constant-time comparison and
    /// sliding-window brute-force rate limiting, returning a new session token on success.
    pub fn login(&self, password: &str) -> Result<String, LoginError> {
        let Some(cred) = &self.credential else {
            return Err(LoginError::NotConfigured);
        };

        let now = Instant::now();
        {
            let mut fails = self.failed_attempts.lock().unwrap();
            while let Some(&front) = fails.front() {
                if now.duration_since(front) > RATE_LIMIT_WINDOW {
                    fails.pop_front();
                } else {
                    break;
                }
            }
            if fails.len() >= MAX_FAILED_ATTEMPTS {
                return Err(LoginError::RateLimited);
            }
        }

        let candidate = salted_digest(&cred.salt, password);
        if ct_eq(&candidate, &cred.digest) {
            let token = random_hex(32);
            let mut sessions = self.sessions.lock().unwrap();
            sessions.retain(|_, exp| *exp > now);
            sessions.insert(token.clone(), now + SESSION_TTL);
            Ok(token)
        } else {
            let mut fails = self.failed_attempts.lock().unwrap();
            fails.push_back(now);
            Err(LoginError::InvalidPassword)
        }
    }

    pub fn is_authenticated_cookie(&self, cookie_header: Option<&str>) -> bool {
        let Some(token) = cookie_header.and_then(extract_admin_cookie) else {
            return false;
        };
        let now = Instant::now();
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, exp| *exp > now);
        sessions.contains_key(token)
    }

    pub fn logout_cookie(&self, cookie_header: Option<&str>) {
        if let Some(token) = cookie_header.and_then(extract_admin_cookie) {
            let mut sessions = self.sessions.lock().unwrap();
            sessions.remove(token);
        }
    }
}

pub fn extract_admin_cookie(cookie_header: &str) -> Option<&str> {
    for part in cookie_header.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=') {
            if k.trim() == ADMIN_COOKIE_NAME && !v.trim().is_empty() {
                return Some(v.trim());
            }
        }
    }
    None
}

fn parse_salted_sha256(spec: &str) -> Result<SaltedSha256, String> {
    let mut parts = spec.splitn(3, ':');
    let scheme = parts.next().unwrap_or("");
    let salt = parts.next().unwrap_or("");
    let hex_digest = parts.next().unwrap_or("");
    if scheme != "sha256" || salt.is_empty() || hex_digest.len() != 64 {
        return Err(
            "Invalid admin password hash format (expected 'sha256:<salt>:<64-hex-chars>')".into(),
        );
    }
    let digest = decode_hex_32(hex_digest)?;
    Ok(SaltedSha256 {
        salt: salt.to_string(),
        digest,
    })
}

fn salted_digest(salt: &str, password: &str) -> [u8; 32] {
    let mut buf = Vec::with_capacity(salt.len() + 1 + password.len());
    buf.extend_from_slice(salt.as_bytes());
    buf.push(b':');
    buf.extend_from_slice(password.as_bytes());
    sha256(&buf)
}

fn ct_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn random_hex(num_bytes: usize) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut rng = rand::rng();
    let mut out = String::with_capacity(num_bytes * 2);
    for _ in 0..num_bytes {
        let b: u8 = rng.random();
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn decode_hex_32(hex: &str) -> Result<[u8; 32], String> {
    if hex.len() != 64 {
        return Err("expected 64 hex characters for SHA-256 digest".into());
    }
    let mut out = [0u8; 32];
    let bytes = hex.as_bytes();
    for i in 0..32 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(format!("invalid hex digit '{}'", b as char)),
    }
}

pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

/// Zero-dependency FIPS 180-4 SHA-256 implementation.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.as_chunks::<64>().0 {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_test_vectors() {
        assert_eq!(
            encode_hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            encode_hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            encode_hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn salted_hash_and_plaintext_auth_sessions_and_rate_limiting() {
        // Test salted hash matching `printf '%s:%s' "$salt" "$pw" | sha256sum`
        let salt = "a1b2c3d4";
        let digest = encode_hex(&sha256(b"a1b2c3d4:supersecret"));
        let hash_spec = format!("sha256:{}:{}", salt, digest);

        let auth = AdminAuth::from_config(Some(&hash_spec), None).unwrap();
        assert!(auth.is_configured());
        assert_eq!(auth.login("wrong"), Err(LoginError::InvalidPassword));

        let token = auth
            .login("supersecret")
            .expect("valid password should log in");
        let cookie = format!("other=1; {}={}", ADMIN_COOKIE_NAME, token);
        assert!(auth.is_authenticated_cookie(Some(&cookie)));

        auth.logout_cookie(Some(&cookie));
        assert!(!auth.is_authenticated_cookie(Some(&cookie)));

        // Plaintext mode + rate limit after 5 failed attempts
        let plain_auth = AdminAuth::from_config(None, Some("pi-pass")).unwrap();
        for _ in 0..MAX_FAILED_ATTEMPTS {
            assert_eq!(plain_auth.login("nope"), Err(LoginError::InvalidPassword));
        }
        assert_eq!(plain_auth.login("pi-pass"), Err(LoginError::RateLimited));
    }
}
