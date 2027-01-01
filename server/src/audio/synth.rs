use crate::games::AudioCommand;
use protocol::Side;
use std::f32::consts::{PI, TAU};

pub const SAMPLE_RATE: f32 = 48_000.0;
const MAX_VOICES: usize = 12;

/// Inharmonic modal ratios producing a bright metallic puck ring.
const METALLIC_RATIOS: [f32; 5] = [1.0, 2.756, 5.404, 8.933, 13.34];
const METALLIC_GAINS: [f32; 5] = [0.45, 0.30, 0.16, 0.08, 0.04];

#[derive(Debug, Clone, Copy)]
struct ModalVoice {
    active: bool,
    base_freq: f32,
    phases: [f32; 5],
    amps: [f32; 5],
    decays: [f32; 5],
    noise_amp: f32,
    noise_decay: f32,
    pan: f32,
}

impl ModalVoice {
    const INACTIVE: Self = Self {
        active: false,
        base_freq: 440.0,
        phases: [0.0; 5],
        amps: [0.0; 5],
        decays: [0.999; 5],
        noise_amp: 0.0,
        noise_decay: 0.99,
        pan: 0.0,
    };

    fn trigger_metallic(&mut self, base_freq: f32, intensity: f32, pan: f32, ring_secs: f32) {
        self.active = true;
        self.base_freq = base_freq;
        self.phases = [0.0; 5];
        self.pan = pan.clamp(-1.0, 1.0);
        let gain = intensity.clamp(0.05, 1.0) * 0.55;
        for i in 0..5 {
            // Higher partials decay faster, brighter on harder hits.
            let partial_time =
                (ring_secs / (1.0 + i as f32 * (1.35 - 0.55 * intensity))).max(0.015);
            self.amps[i] = gain * METALLIC_GAINS[i] * (0.65 + 0.35 * intensity);
            self.decays[i] = (-1.0 / (partial_time * SAMPLE_RATE)).exp();
        }
        self.noise_amp = gain * 0.35;
        self.noise_decay = (-1.0 / (0.008 * SAMPLE_RATE)).exp();
    }

    fn trigger_chime(&mut self, base_freq: f32, pan: f32) {
        self.active = true;
        self.base_freq = base_freq;
        self.phases = [0.0; 5];
        self.pan = pan.clamp(-1.0, 1.0);
        let harmonic_gains = [0.35, 0.22, 0.14, 0.0, 0.0];
        for i in 0..5 {
            self.amps[i] = harmonic_gains[i];
            self.decays[i] = (-1.0 / (0.45 * SAMPLE_RATE)).exp();
        }
        self.noise_amp = 0.0;
        self.noise_decay = 0.99;
    }

    fn next_sample(&mut self, noise: f32) -> (f32, f32) {
        if !self.active {
            return (0.0, 0.0);
        }
        let mut mono = 0.0_f32;
        let mut max_amp = 0.0_f32;

        for i in 0..5 {
            let a = self.amps[i];
            if a > 1e-5 {
                let freq = self.base_freq * METALLIC_RATIOS[i];
                if freq < SAMPLE_RATE * 0.45 {
                    self.phases[i] = (self.phases[i] + TAU * freq / SAMPLE_RATE) % TAU;
                    mono += self.phases[i].sin() * a;
                }
                self.amps[i] *= self.decays[i];
                if self.amps[i] > max_amp {
                    max_amp = self.amps[i];
                }
            }
        }

        if self.noise_amp > 1e-5 {
            mono += noise * self.noise_amp;
            self.noise_amp *= self.noise_decay;
            if self.noise_amp > max_amp {
                max_amp = self.noise_amp;
            }
        }

        if max_amp < 1e-4 {
            self.active = false;
        }

        let left_gain = ((1.0 - self.pan) * 0.5).sqrt();
        let right_gain = ((1.0 + self.pan) * 0.5).sqrt();
        (mono * left_gain, mono * right_gain)
    }
}

/// Continuous lightsaber-like whoosh / resonant filter-sweep generator driven
/// by real-time mallet speed.
#[derive(Debug, Clone, Copy)]
struct WhooshChannel {
    target_speed: f32,
    smooth_speed: f32,
    phase_a: f32,
    phase_b: f32,
    // 2-pole Chamberlin State Variable Filter state
    svf_low: f32,
    svf_band: f32,
    pan: f32,
}

impl WhooshChannel {
    fn new(pan: f32) -> Self {
        Self {
            target_speed: 0.0,
            smooth_speed: 0.0,
            phase_a: 0.0,
            phase_b: 0.0,
            svf_low: 0.0,
            svf_band: 0.0,
            pan,
        }
    }

    fn set_speed(&mut self, speed: f32) {
        self.target_speed = speed.clamp(0.0, 4.0);
    }

    fn next_sample(&mut self, noise: f32) -> (f32, f32) {
        // One-pole parameter smoothing (~22 ms time constant) eliminates zipper noise.
        let alpha = 1.0 - (-1.0 / (0.022 * SAMPLE_RATE)).exp();
        self.smooth_speed += (self.target_speed - self.smooth_speed) * alpha;

        // Normalize speed into [0, 1] with small deadzone so idle mallets are silent.
        let norm = ((self.smooth_speed - 0.06) / 2.6).clamp(0.0, 1.0);
        if norm < 1e-4 {
            self.svf_low *= 0.995;
            self.svf_band *= 0.995;
            return (0.0, 0.0);
        }

        // Pitch-bent dual sawtooth hum (lightsaber plasma core) + air whoosh noise.
        let f_a = 82.0 + norm * 78.0;
        let f_b = f_a * 1.013;
        self.phase_a = (self.phase_a + f_a / SAMPLE_RATE) % 1.0;
        self.phase_b = (self.phase_b + f_b / SAMPLE_RATE) % 1.0;
        let saw_a = self.phase_a * 2.0 - 1.0;
        let saw_b = self.phase_b * 2.0 - 1.0;

        let exciter = (saw_a + saw_b) * 0.24 + noise * (0.18 + 0.35 * norm);

        // Resonant SVF bandpass/lowpass sweep from 190 Hz up to 2200 Hz.
        let cutoff = (190.0 + norm * norm * 2010.0).min(SAMPLE_RATE * 0.22);
        let f = 2.0 * (PI * cutoff / SAMPLE_RATE).sin();
        let q_damp = 0.28 + (1.0 - norm) * 0.35; // more resonant sweep at high speed

        let high = exciter - self.svf_low - q_damp * self.svf_band;
        self.svf_band += f * high;
        self.svf_low += f * self.svf_band;

        // Clamp SVF state for unconditional numerical stability.
        self.svf_band = self.svf_band.clamp(-4.0, 4.0);
        self.svf_low = self.svf_low.clamp(-4.0, 4.0);

        let env = norm * norm * 0.34;
        let mono = (self.svf_band * 0.72 + self.svf_low * 0.28) * env;
        let left_gain = ((1.0 - self.pan) * 0.5).sqrt();
        let right_gain = ((1.0 + self.pan) * 0.5).sqrt();
        (mono * left_gain, mono * right_gain)
    }
}

/// Continuous engine hum + off-track gravel texture for Top-Down Racer.
#[derive(Debug, Clone, Copy)]
struct EngineChannel {
    target_speed: f32,
    smooth_speed: f32,
    target_off_track: f32,
    smooth_off_track: f32,
    phase_a: f32,
    phase_b: f32,
    lp_state: f32,
}

impl EngineChannel {
    fn new() -> Self {
        Self {
            target_speed: 0.0,
            smooth_speed: 0.0,
            target_off_track: 0.0,
            smooth_off_track: 0.0,
            phase_a: 0.0,
            phase_b: 0.0,
            lp_state: 0.0,
        }
    }

    fn set_state(&mut self, speed: f32, off_track: f32) {
        self.target_speed = speed.clamp(0.0, 1.0);
        self.target_off_track = off_track.clamp(0.0, 1.0);
    }

    fn next_sample(&mut self, noise: f32) -> (f32, f32) {
        let alpha = 1.0 - (-1.0 / (0.030 * SAMPLE_RATE)).exp();
        self.smooth_speed += (self.target_speed - self.smooth_speed) * alpha;
        self.smooth_off_track += (self.target_off_track - self.smooth_off_track) * alpha;

        if self.smooth_speed < 0.01 && self.smooth_off_track < 0.01 {
            return (0.0, 0.0);
        }

        // Warm 2-oscillator kart/rally engine purr rising from 58 Hz to 168 Hz
        let f_a = 58.0 + self.smooth_speed * 110.0;
        let f_b = f_a * 1.503;
        self.phase_a = (self.phase_a + f_a / SAMPLE_RATE) % 1.0;
        self.phase_b = (self.phase_b + f_b / SAMPLE_RATE) % 1.0;

        let tri_a = 1.0 - 4.0 * (self.phase_a - 0.5).abs();
        let saw_b = self.phase_b * 2.0 - 1.0;
        let raw = tri_a * 0.55 + saw_b * 0.25 + noise * (0.28 * self.smooth_off_track);

        // Gentle 1-pole lowpass softens harmonics so it sits nicely under SFX
        let cutoff = 280.0 + self.smooth_speed * 620.0 + self.smooth_off_track * 400.0;
        let lp_a = (TAU * cutoff / SAMPLE_RATE).clamp(0.01, 0.45);
        self.lp_state += (raw - self.lp_state) * lp_a;

        let gain = (self.smooth_speed * 0.14 + self.smooth_off_track * 0.08).clamp(0.0, 0.22);
        let mono = self.lp_state * gain;
        (mono, mono)
    }
}

/// Pure-Rust real-time DSP synthesizer (zero heap allocations in `render_interleaved_i16`).
pub struct SynthEngine {
    voices: [ModalVoice; MAX_VOICES],
    next_voice: usize,
    left_whoosh: WhooshChannel,
    right_whoosh: WhooshChannel,
    engine: EngineChannel,
    rng_state: u32,
}

impl Default for SynthEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl SynthEngine {
    pub fn new() -> Self {
        Self {
            voices: [ModalVoice::INACTIVE; MAX_VOICES],
            next_voice: 0,
            left_whoosh: WhooshChannel::new(-0.55),
            right_whoosh: WhooshChannel::new(0.55),
            engine: EngineChannel::new(),
            rng_state: 0x1234_5678,
        }
    }

    pub fn handle_command(&mut self, cmd: AudioCommand) {
        match cmd {
            AudioCommand::PuckMalletImpact { intensity, pan } => {
                let jitter = 0.94 + self.next_unit_f32() * 0.12;
                let freq = (520.0 + intensity * 260.0) * jitter;
                self.alloc_voice()
                    .trigger_metallic(freq, intensity, pan, 0.26);
            }
            AudioCommand::PuckRailImpact { intensity, pan } => {
                let jitter = 0.95 + self.next_unit_f32() * 0.10;
                let freq = (340.0 + intensity * 140.0) * jitter;
                self.alloc_voice()
                    .trigger_metallic(freq, intensity * 0.85, pan, 0.13);
            }
            AudioCommand::PuckObstacleImpact { intensity, pan } => {
                let jitter = 0.92 + self.next_unit_f32() * 0.16;
                let freq = (680.0 + intensity * 320.0) * jitter;
                self.alloc_voice()
                    .trigger_metallic(freq, intensity * 0.95, pan, 0.22);
            }
            AudioCommand::GoalScored { side } => {
                let pan = match side {
                    Side::Left => -0.3,
                    Side::Right => 0.3,
                };
                self.alloc_voice().trigger_chime(440.0, pan);
                self.alloc_voice().trigger_chime(659.25, -pan);
            }
            AudioCommand::MatchEnded => {
                self.alloc_voice().trigger_chime(523.25, -0.3);
                self.alloc_voice().trigger_chime(783.99, 0.3);
            }
            AudioCommand::MalletMotion {
                left_speed,
                right_speed,
            } => {
                self.left_whoosh.set_speed(left_speed);
                self.right_whoosh.set_speed(right_speed);
            }
            AudioCommand::CountdownBeep { final_go } => {
                if final_go {
                    self.alloc_voice().trigger_chime(880.0, 0.0);
                    self.alloc_voice().trigger_chime(1318.5, 0.0);
                } else {
                    self.alloc_voice().trigger_chime(440.0, 0.0);
                }
            }
            AudioCommand::CarBump { intensity, pan } => {
                let jitter = 0.92 + self.next_unit_f32() * 0.16;
                let freq = (140.0 + intensity * 90.0) * jitter;
                self.alloc_voice()
                    .trigger_metallic(freq, intensity * 0.9, pan, 0.11);
            }
            AudioCommand::LapCompleted { final_lap } => {
                if final_lap {
                    self.alloc_voice().trigger_chime(587.33, -0.25);
                    self.alloc_voice().trigger_chime(880.0, 0.25);
                } else {
                    self.alloc_voice().trigger_chime(523.25, 0.0);
                }
            }
            AudioCommand::EngineHum {
                total_speed,
                off_track,
            } => {
                self.engine.set_state(total_speed, off_track);
            }
            AudioCommand::SilenceContinuous => {
                self.left_whoosh.set_speed(0.0);
                self.right_whoosh.set_speed(0.0);
                self.engine.set_state(0.0, 0.0);
            }
        }
    }

    pub fn render_stereo_f32(&mut self, out: &mut [f32]) {
        let (frames, _) = out.as_chunks_mut::<2>();
        for frame in frames {
            let noise = self.next_bipolar_noise();
            let (mut l, mut r) = (0.0_f32, 0.0_f32);

            for v in &mut self.voices {
                if v.active {
                    let (vl, vr) = v.next_sample(noise);
                    l += vl;
                    r += vr;
                }
            }

            let (wl, wr) = self.left_whoosh.next_sample(noise);
            l += wl;
            r += wr;
            let (wl2, wr2) = self.right_whoosh.next_sample(noise);
            l += wl2;
            r += wr2;
            let (el, er) = self.engine.next_sample(noise);
            l += el;
            r += er;

            // Gentle soft limiter prevents digital harsh clipping on simultaneous hits.
            frame[0] = (l * 0.9).tanh();
            frame[1] = (r * 0.9).tanh();
        }
    }

    pub fn render_interleaved_i16(&mut self, out: &mut [i16]) {
        let (frames, _) = out.as_chunks_mut::<2>();
        for frame in frames {
            let mut tmp = [0.0_f32; 2];
            self.render_stereo_f32(&mut tmp);
            frame[0] = (tmp[0].clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
            frame[1] = (tmp[1].clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        }
    }

    fn alloc_voice(&mut self) -> &mut ModalVoice {
        let idx = self.next_voice % MAX_VOICES;
        self.next_voice = self.next_voice.wrapping_add(1);
        &mut self.voices[idx]
    }

    fn next_u32(&mut self) -> u32 {
        // Fast xorshift32 (audio-thread safe, zero syscalls).
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng_state = x;
        x
    }

    fn next_unit_f32(&mut self) -> f32 {
        (self.next_u32() as f32) / (u32::MAX as f32)
    }

    fn next_bipolar_noise(&mut self) -> f32 {
        self.next_unit_f32() * 2.0 - 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(samples: &[f32]) -> f32 {
        let sum: f32 = samples.iter().map(|s| s * s).sum();
        (sum / samples.len().max(1) as f32).sqrt()
    }

    #[test]
    fn metallic_impact_produces_bounded_decaying_signal() {
        let mut synth = SynthEngine::new();
        synth.handle_command(AudioCommand::PuckMalletImpact {
            intensity: 0.9,
            pan: 0.0,
        });

        let mut early = vec![0.0_f32; 1024];
        let mut late = vec![0.0_f32; 1024];
        synth.render_stereo_f32(&mut early);
        // Skip ~0.4s
        let mut skip = vec![0.0_f32; 40_000];
        synth.render_stereo_f32(&mut skip);
        synth.render_stereo_f32(&mut late);

        assert!(early.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(rms(&early) > 0.05, "expected audible metallic impact");
        assert!(
            rms(&late) < rms(&early) * 0.25,
            "impact should decay cleanly"
        );
    }

    #[test]
    fn lightsaber_whoosh_tracks_mallet_speed() {
        let mut synth = SynthEngine::new();
        let mut idle = vec![0.0_f32; 2048];
        synth.render_stereo_f32(&mut idle);
        assert!(rms(&idle) < 1e-4, "stationary mallets must be silent");

        synth.handle_command(AudioCommand::MalletMotion {
            left_speed: 2.5,
            right_speed: 0.0,
        });
        let mut warmup = vec![0.0_f32; 4096];
        let mut moving = vec![0.0_f32; 2048];
        synth.render_stereo_f32(&mut warmup);
        synth.render_stereo_f32(&mut moving);

        assert!(moving.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(
            rms(&moving) > 0.01,
            "fast mallet movement should produce continuous whoosh energy"
        );
    }

    #[test]
    fn racer_audio_cues_produce_bounded_signal() {
        let mut synth = SynthEngine::new();
        synth.handle_command(AudioCommand::CountdownBeep { final_go: true });
        synth.handle_command(AudioCommand::CarBump {
            intensity: 0.75,
            pan: -0.2,
        });
        synth.handle_command(AudioCommand::EngineHum {
            total_speed: 0.85,
            off_track: 0.4,
        });
        let mut buf = vec![0.0_f32; 4096];
        synth.render_stereo_f32(&mut buf);
        assert!(buf.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(rms(&buf) > 0.02, "expected audible racing synth output");
    }
}
