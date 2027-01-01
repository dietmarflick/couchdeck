pub mod alsa_sink;
pub mod synth;

use crate::audio::alsa_sink::create_audio_sink;
use crate::audio::synth::{SynthEngine, SAMPLE_RATE};
use crate::games::AudioCommand;
use crossbeam_queue::ArrayQueue;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

const AUDIO_QUEUE_CAPACITY: usize = 256;
const BLOCK_FRAMES: usize = 256; // ~5.33 ms at 48 kHz

#[derive(Clone)]
pub struct AudioHandle {
    queue: Arc<ArrayQueue<AudioCommand>>,
    running: Arc<AtomicBool>,
}

impl AudioHandle {
    /// Non-blocking send from the 120 Hz simulation loop. Drops gracefully if full.
    pub fn send(&self, cmd: AudioCommand) {
        let _ = self.queue.push(cmd);
    }

    pub fn shutdown(&self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

pub fn spawn_audio_thread(no_audio: bool) -> (AudioHandle, JoinHandle<()>) {
    let queue = Arc::new(ArrayQueue::new(AUDIO_QUEUE_CAPACITY));
    let running = Arc::new(AtomicBool::new(true));

    let handle = AudioHandle {
        queue: Arc::clone(&queue),
        running: Arc::clone(&running),
    };

    let join = thread::Builder::new()
        .name("couchdeck-audio-dsp".into())
        .spawn(move || {
            let mut sink = create_audio_sink(no_audio, SAMPLE_RATE as u32);
            let mut synth = SynthEngine::new();
            let mut pcm_buf = [0_i16; BLOCK_FRAMES * 2];

            while running.load(Ordering::Relaxed) {
                while let Some(cmd) = queue.pop() {
                    synth.handle_command(cmd);
                }
                synth.render_interleaved_i16(&mut pcm_buf);
                sink.write_interleaved_i16(&pcm_buf);
            }
        })
        .expect("failed to spawn audio DSP thread");

    (handle, join)
}
