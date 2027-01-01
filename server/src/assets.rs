include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));

pub fn lookup_asset(req_path: &str) -> Option<(&'static [u8], String)> {
    let normalized = req_path.trim_start_matches('/');
    let key = if normalized.is_empty() {
        "index.html"
    } else {
        normalized
    };

    let bytes = get_embedded_asset(key)?;
    let mime = mime_guess::from_path(key)
        .first_or_octet_stream()
        .essence_str()
        .to_string();
    Some((bytes, mime))
}
