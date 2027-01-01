pub mod alsa_sink;
pub mod synth;

use crate::audio::alsa_sink::create_audio_sink;
use crate::audio::synth::{SynthEngine, SAMPLE_RATE};
use crate::games::AudioCommand;
use crossbeam_queue::ArrayQueue;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};

const AUDIO_QUEUE_CAPACITY: usize = 256;
const BLOCK_FRAMES: usize = 256; // ~5.33 ms at 48 kHz

/// Detachable audio command handle shared with the simulation loop.
/// When detached (Standby mode), `send` is a lock-free no-op and zero audio
/// threads or ALSA handles exist.
#[derive(Clone, Default)]
pub struct AudioHandle {
    queue: Arc<RwLock<Option<Arc<ArrayQueue<AudioCommand>>>>>,
}

impl AudioHandle {
    pub fn detached() -> Self {
        Self {
            queue: Arc::new(RwLock::new(None)),
        }
    }

    /// Non-blocking send from the 120 Hz simulation loop. Drops gracefully if full
    /// or if audio is currently detached (standby).
    pub fn send(&self, cmd: AudioCommand) {
        if let Ok(guard) = self.queue.read() {
            if let Some(q) = guard.as_ref() {
                let _ = q.push(cmd);
            }
        }
    }

    pub fn attach(&self, queue: Arc<ArrayQueue<AudioCommand>>) {
        if let Ok(mut guard) = self.queue.write() {
            *guard = Some(queue);
        }
    }

    pub fn detach(&self) {
        if let Ok(mut guard) = self.queue.write() {
            *guard = None;
        }
    }
}

pub struct AudioThreadGuard {
    running: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    sink_handle: AudioHandle,
}

impl AudioThreadGuard {
    pub fn stop(&mut self) {
        self.sink_handle.detach();
        self.running.store(false, Ordering::Relaxed);
        if let Some(join) = self.handle.take() {
            let _ = join.join();
        }
    }
}

impl Drop for AudioThreadGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Spawns the dedicated real-time audio synthesis thread and attaches it to
/// `audio_handle`. When `no_audio` is true, returns a silent no-op guard with
/// zero background thread overhead!
pub fn start_audio_thread(no_audio: bool, audio_handle: AudioHandle) -> AudioThreadGuard {
    let running = Arc::new(AtomicBool::new(true));
    if no_audio {
        audio_handle.detach();
        tracing::info!("Audio disabled (--no-audio; zero audio thread overhead)");
        return AudioThreadGuard {
            running,
            handle: None,
            sink_handle: audio_handle,
        };
    }

    let queue = Arc::new(ArrayQueue::new(AUDIO_QUEUE_CAPACITY));
    audio_handle.attach(Arc::clone(&queue));
    let thread_running = Arc::clone(&running);

    let join = thread::Builder::new()
        .name("couchdeck-audio-dsp".into())
        .spawn(move || {
            let mut sink = create_audio_sink(false, SAMPLE_RATE as u32);
            if sink.name() == "null" {
                // No ALSA device available: avoid spinning a 200 Hz null loop.
                while thread_running.load(Ordering::Relaxed) {
                    while queue.pop().is_some() {}
                    thread::sleep(std::time::Duration::from_millis(100));
                }
                return;
            }
            let mut synth = SynthEngine::new();
            let mut pcm_buf = [0_i16; BLOCK_FRAMES * 2];

            while thread_running.load(Ordering::Relaxed) {
                while let Some(cmd) = queue.pop() {
                    synth.handle_command(cmd);
                }
                synth.render_interleaved_i16(&mut pcm_buf);
                sink.write_interleaved_i16(&pcm_buf);
            }
        })
        .expect("failed to spawn audio DSP thread");

    AudioThreadGuard {
        running,
        handle: Some(join),
        sink_handle: audio_handle,
    }
}
