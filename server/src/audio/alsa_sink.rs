use std::ffi::CString;

/// Abstract audio output sink driven by the dedicated real-time DSP thread.
pub trait AudioSink: Send {
    fn write_interleaved_i16(&mut self, samples: &[i16]);
    fn name(&self) -> &'static str;
}

/// Silent fallback sink used with `--no-audio` or when ALSA is unavailable.
pub struct NullAudioSink;

impl AudioSink for NullAudioSink {
    fn write_interleaved_i16(&mut self, _samples: &[i16]) {
        // Pace at roughly real-time so the audio thread doesn't busy-spin.
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    fn name(&self) -> &'static str {
        "null"
    }
}

/// Linux ALSA PCM sink that loads `libasound.so.2` dynamically at runtime via
/// `dlopen`, avoiding compile-time `libasound2-dev` headers while retaining
/// full Raspberry Pi ALSA plugin support (`default`, HDMI `plughw`, `dmix`).
#[cfg(target_os = "linux")]
pub struct AlsaSink {
    _lib: *mut libc::c_void,
    pcm: *mut libc::c_void,
    writei:
        unsafe extern "C" fn(*mut libc::c_void, *const libc::c_void, libc::c_ulong) -> libc::c_long,
    recover: unsafe extern "C" fn(*mut libc::c_void, libc::c_int, libc::c_int) -> libc::c_int,
    close: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
}

#[cfg(target_os = "linux")]
unsafe impl Send for AlsaSink {}

#[cfg(target_os = "linux")]
impl AlsaSink {
    pub fn open_default(sample_rate: u32) -> Result<Self, String> {
        const SND_PCM_STREAM_PLAYBACK: libc::c_int = 0;
        const SND_PCM_FORMAT_S16_LE: libc::c_int = 2;
        const SND_PCM_ACCESS_RW_INTERLEAVED: libc::c_int = 3;

        let lib_name = CString::new("libasound.so.2").unwrap();
        let lib = unsafe { libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW) };
        if lib.is_null() {
            return Err("libasound.so.2 not found on system".into());
        }

        unsafe {
            let sym = |name: &str| -> Result<*mut libc::c_void, String> {
                let c = CString::new(name).unwrap();
                let ptr = libc::dlsym(lib, c.as_ptr());
                if ptr.is_null() {
                    Err(format!("missing ALSA symbol {}", name))
                } else {
                    Ok(ptr)
                }
            };

            let open_fn: unsafe extern "C" fn(
                *mut *mut libc::c_void,
                *const libc::c_char,
                libc::c_int,
                libc::c_int,
            ) -> libc::c_int = std::mem::transmute(sym("snd_pcm_open")?);

            let set_params_fn: unsafe extern "C" fn(
                *mut libc::c_void,
                libc::c_int,
                libc::c_int,
                libc::c_uint,
                libc::c_uint,
                libc::c_int,
                libc::c_uint,
            ) -> libc::c_int = std::mem::transmute(sym("snd_pcm_set_params")?);

            let writei: unsafe extern "C" fn(
                *mut libc::c_void,
                *const libc::c_void,
                libc::c_ulong,
            ) -> libc::c_long = std::mem::transmute(sym("snd_pcm_writei")?);

            let recover: unsafe extern "C" fn(
                *mut libc::c_void,
                libc::c_int,
                libc::c_int,
            ) -> libc::c_int = std::mem::transmute(sym("snd_pcm_recover")?);

            let close: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int =
                std::mem::transmute(sym("snd_pcm_close")?);

            let dev = CString::new("default").unwrap();
            let mut pcm: *mut libc::c_void = std::ptr::null_mut();
            let rc = open_fn(&mut pcm, dev.as_ptr(), SND_PCM_STREAM_PLAYBACK, 0);
            if rc < 0 || pcm.is_null() {
                libc::dlclose(lib);
                return Err(format!("snd_pcm_open('default') failed (rc={})", rc));
            }

            // 20 ms latency target (20_000 us) balances Pi 3+ stability & crisp responsiveness.
            let rc = set_params_fn(
                pcm,
                SND_PCM_FORMAT_S16_LE,
                SND_PCM_ACCESS_RW_INTERLEAVED,
                2,
                sample_rate,
                1,      // allow soft resample
                20_000, // latency in microseconds
            );
            if rc < 0 {
                close(pcm);
                libc::dlclose(lib);
                return Err(format!("snd_pcm_set_params failed (rc={})", rc));
            }

            Ok(Self {
                _lib: lib,
                pcm,
                writei,
                recover,
                close,
            })
        }
    }
}

#[cfg(target_os = "linux")]
impl AudioSink for AlsaSink {
    fn write_interleaved_i16(&mut self, samples: &[i16]) {
        let frames = (samples.len() / 2) as libc::c_ulong;
        if frames == 0 {
            return;
        }
        unsafe {
            let written = (self.writei)(self.pcm, samples.as_ptr() as *const libc::c_void, frames);
            if written < 0 {
                // Recover cleanly from EPIPE (underrun) or ESTRPIPE (suspend).
                let _ = (self.recover)(self.pcm, written as libc::c_int, 1);
            }
        }
    }

    fn name(&self) -> &'static str {
        "alsa(default)"
    }
}

#[cfg(target_os = "linux")]
impl Drop for AlsaSink {
    fn drop(&mut self) {
        unsafe {
            (self.close)(self.pcm);
            libc::dlclose(self._lib);
        }
    }
}

pub fn create_audio_sink(no_audio: bool, sample_rate: u32) -> Box<dyn AudioSink> {
    if no_audio {
        return Box::new(NullAudioSink);
    }
    #[cfg(target_os = "linux")]
    {
        match AlsaSink::open_default(sample_rate) {
            Ok(sink) => {
                tracing::info!("Audio output initialized: {}", sink.name());
                return Box::new(sink);
            }
            Err(err) => {
                tracing::warn!(
                    "ALSA audio unavailable ({}); falling back to silent null sink",
                    err
                );
            }
        }
    }
    Box::new(NullAudioSink)
}
