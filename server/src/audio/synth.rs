use crate::games::AudioCommand;
use protocol::{ObstacleShape, Side};
use std::f32::consts::{PI, TAU};

pub const SAMPLE_RATE: f32 = 48_000.0;
const MAX_VOICES: usize = 14;
const MAX_NAVAL_VOICES: usize = 4;
const MAX_SWEEP_VOICES: usize = 4;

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

/// Zero-allocation naval SFX voice for Battleship (cannon boom, water splash,
/// explosion rumble, sinking klaxon, and sonar placement ping).
#[derive(Debug, Clone, Copy)]
struct NavalVoice {
    active: bool,
    tone_phase: f32,
    tone_phase_b: f32,
    freq: f32,
    freq_end: f32,
    freq_decay: f32,
    tone_amp: f32,
    tone_decay: f32,
    horn_amp: f32,
    horn_decay: f32,
    noise_amp: f32,
    noise_decay: f32,
    filter_cutoff: f32,
    filter_end: f32,
    filter_decay: f32,
    use_bandpass: bool,
    svf_low: f32,
    svf_band: f32,
    pan: f32,
}

impl NavalVoice {
    const INACTIVE: Self = Self {
        active: false,
        tone_phase: 0.0,
        tone_phase_b: 0.0,
        freq: 100.0,
        freq_end: 40.0,
        freq_decay: 0.999,
        tone_amp: 0.0,
        tone_decay: 0.999,
        horn_amp: 0.0,
        horn_decay: 0.999,
        noise_amp: 0.0,
        noise_decay: 0.999,
        filter_cutoff: 800.0,
        filter_end: 300.0,
        filter_decay: 0.999,
        use_bandpass: false,
        svf_low: 0.0,
        svf_band: 0.0,
        pan: 0.0,
    };

    fn reset_filters(&mut self, pan: f32) {
        self.active = true;
        self.tone_phase = 0.0;
        self.tone_phase_b = 0.0;
        self.horn_amp = 0.0;
        self.horn_decay = 0.99;
        self.svf_low = 0.0;
        self.svf_band = 0.0;
        self.pan = pan.clamp(-1.0, 1.0);
    }

    fn trigger_cannon(&mut self, pan: f32) {
        self.reset_filters(pan);
        self.freq = 145.0;
        self.freq_end = 38.0;
        self.freq_decay = (-1.0 / (0.09 * SAMPLE_RATE)).exp();
        self.tone_amp = 0.58;
        self.tone_decay = (-1.0 / (0.14 * SAMPLE_RATE)).exp();
        self.noise_amp = 0.42;
        self.noise_decay = (-1.0 / (0.11 * SAMPLE_RATE)).exp();
        self.filter_cutoff = 520.0;
        self.filter_end = 180.0;
        self.filter_decay = (-1.0 / (0.12 * SAMPLE_RATE)).exp();
        self.use_bandpass = false;
    }

    fn trigger_splash(&mut self, pan: f32) {
        self.reset_filters(pan);
        self.freq = 320.0;
        self.freq_end = 180.0;
        self.freq_decay = (-1.0 / (0.08 * SAMPLE_RATE)).exp();
        self.tone_amp = 0.14;
        self.tone_decay = (-1.0 / (0.06 * SAMPLE_RATE)).exp();
        self.noise_amp = 0.52;
        self.noise_decay = (-1.0 / (0.26 * SAMPLE_RATE)).exp();
        self.filter_cutoff = 1700.0;
        self.filter_end = 420.0;
        self.filter_decay = (-1.0 / (0.20 * SAMPLE_RATE)).exp();
        self.use_bandpass = true;
    }

    fn trigger_explosion(&mut self, pan: f32, heavy: bool) {
        self.reset_filters(pan);
        self.freq = if heavy { 115.0 } else { 180.0 };
        self.freq_end = if heavy { 32.0 } else { 46.0 };
        self.freq_decay = (-1.0 / ((if heavy { 0.35 } else { 0.16 }) * SAMPLE_RATE)).exp();
        self.tone_amp = if heavy { 0.62 } else { 0.52 };
        self.tone_decay = (-1.0 / ((if heavy { 0.55 } else { 0.24 }) * SAMPLE_RATE)).exp();
        self.noise_amp = if heavy { 0.60 } else { 0.48 };
        self.noise_decay = (-1.0 / ((if heavy { 0.65 } else { 0.28 }) * SAMPLE_RATE)).exp();
        self.filter_cutoff = if heavy { 680.0 } else { 900.0 };
        self.filter_end = 140.0;
        self.filter_decay = (-1.0 / ((if heavy { 0.45 } else { 0.22 }) * SAMPLE_RATE)).exp();
        self.use_bandpass = false;
        if heavy {
            self.horn_amp = 0.28;
            self.horn_decay = (-1.0 / (0.72 * SAMPLE_RATE)).exp();
        }
    }

    fn trigger_sonar_click(&mut self) {
        self.reset_filters(0.0);
        self.freq = 980.0;
        self.freq_end = 940.0;
        self.freq_decay = (-1.0 / (0.04 * SAMPLE_RATE)).exp();
        self.tone_amp = 0.24;
        self.tone_decay = (-1.0 / (0.055 * SAMPLE_RATE)).exp();
        self.noise_amp = 0.0;
        self.noise_decay = 0.99;
        self.filter_cutoff = 1200.0;
        self.filter_end = 1200.0;
        self.filter_decay = 1.0;
        self.use_bandpass = false;
    }

    fn next_sample(&mut self, noise: f32) -> (f32, f32) {
        if !self.active {
            return (0.0, 0.0);
        }

        let mut mono = 0.0_f32;

        if self.tone_amp > 1e-4 {
            self.freq = self.freq_end + (self.freq - self.freq_end) * self.freq_decay;
            self.tone_phase = (self.tone_phase + TAU * self.freq / SAMPLE_RATE) % TAU;
            mono += self.tone_phase.sin() * self.tone_amp;
            self.tone_amp *= self.tone_decay;
        }

        if self.horn_amp > 1e-4 {
            // Deep detuned brass-like sinking klaxon
            self.tone_phase_b = (self.tone_phase_b + 185.0 / SAMPLE_RATE) % 1.0;
            let saw = self.tone_phase_b * 2.0 - 1.0;
            mono += saw * self.horn_amp * 0.45;
            self.horn_amp *= self.horn_decay;
        }

        if self.noise_amp > 1e-4 {
            self.filter_cutoff =
                self.filter_end + (self.filter_cutoff - self.filter_end) * self.filter_decay;
            let f = 2.0 * (PI * self.filter_cutoff.min(SAMPLE_RATE * 0.22) / SAMPLE_RATE).sin();
            let q_damp = if self.use_bandpass { 0.38 } else { 0.72 };
            let high = noise - self.svf_low - q_damp * self.svf_band;
            self.svf_band = (self.svf_band + f * high).clamp(-4.0, 4.0);
            self.svf_low = (self.svf_low + f * self.svf_band).clamp(-4.0, 4.0);

            let filtered = if self.use_bandpass {
                self.svf_band
            } else {
                self.svf_low
            };
            mono += filtered * self.noise_amp;
            self.noise_amp *= self.noise_decay;
        }

        if self.tone_amp < 1e-4 && self.noise_amp < 1e-4 && self.horn_amp < 1e-4 {
            self.active = false;
        }

        let left_gain = ((1.0 - self.pan) * 0.5).sqrt();
        let right_gain = ((1.0 + self.pan) * 0.5).sqrt();
        (mono * left_gain, mono * right_gain)
    }
}

/// Zero-allocation pitch-sweep voice for power-shot sub-bass booms,
/// circle-bumper pinball boings, and crisp final-10s countdown pips.
#[derive(Debug, Clone, Copy)]
struct PitchSweepVoice {
    active: bool,
    phase: f32,
    freq: f32,
    freq_end: f32,
    freq_decay: f32,
    amp: f32,
    amp_decay: f32,
    noise_amp: f32,
    noise_decay: f32,
    pan: f32,
}

impl PitchSweepVoice {
    const INACTIVE: Self = Self {
        active: false,
        phase: 0.0,
        freq: 200.0,
        freq_end: 100.0,
        freq_decay: 0.999,
        amp: 0.0,
        amp_decay: 0.999,
        noise_amp: 0.0,
        noise_decay: 0.99,
        pan: 0.0,
    };

    fn trigger_power_boom(&mut self, intensity: f32, pan: f32) {
        self.active = true;
        self.phase = 0.0;
        self.freq = 155.0 + intensity * 35.0;
        self.freq_end = 42.0;
        self.freq_decay = (-1.0 / (0.045 * SAMPLE_RATE)).exp();
        self.amp = 0.42 * intensity.clamp(0.4, 1.0);
        self.amp_decay = (-1.0 / (0.11 * SAMPLE_RATE)).exp();
        self.noise_amp = 0.28 * intensity.clamp(0.4, 1.0);
        self.noise_decay = (-1.0 / (0.018 * SAMPLE_RATE)).exp();
        self.pan = pan.clamp(-1.0, 1.0);
    }

    fn trigger_boing(&mut self, intensity: f32, pan: f32) {
        self.active = true;
        self.phase = 0.0;
        self.freq = 360.0;
        self.freq_end = 680.0 + intensity * 120.0;
        self.freq_decay = (-1.0 / (0.055 * SAMPLE_RATE)).exp();
        self.amp = 0.34 * intensity.clamp(0.25, 1.0);
        self.amp_decay = (-1.0 / (0.14 * SAMPLE_RATE)).exp();
        self.noise_amp = 0.0;
        self.noise_decay = 0.99;
        self.pan = pan.clamp(-1.0, 1.0);
    }

    fn trigger_pip(&mut self, freq: f32) {
        self.active = true;
        self.phase = 0.0;
        self.freq = freq;
        self.freq_end = freq;
        self.freq_decay = 1.0;
        self.amp = 0.24;
        self.amp_decay = (-1.0 / (0.055 * SAMPLE_RATE)).exp();
        self.noise_amp = 0.0;
        self.noise_decay = 0.99;
        self.pan = 0.0;
    }

    fn next_sample(&mut self, noise: f32) -> (f32, f32) {
        if !self.active {
            return (0.0, 0.0);
        }
        self.freq = self.freq_end + (self.freq - self.freq_end) * self.freq_decay;
        self.phase = (self.phase + TAU * self.freq / SAMPLE_RATE) % TAU;
        let mut mono = self.phase.sin() * self.amp;
        self.amp *= self.amp_decay;

        if self.noise_amp > 1e-4 {
            mono += noise * self.noise_amp;
            self.noise_amp *= self.noise_decay;
        }
        if self.amp < 1e-4 && self.noise_amp < 1e-4 {
            self.active = false;
        }

        let left_gain = ((1.0 - self.pan) * 0.5).sqrt();
        let right_gain = ((1.0 + self.pan) * 0.5).sqrt();
        (mono * left_gain, mono * right_gain)
    }
}

/// Zero-allocation brass arena goal horn + crowd cheer swell, and hockey end-of-period buzzer.
#[derive(Debug, Clone, Copy)]
struct ArenaHornVoice {
    active: bool,
    is_buzzer: bool,
    elapsed_samples: u32,
    duration_samples: u32,
    phases: [f32; 4],
    freqs: [f32; 4],
    lp_state: f32,
    crowd_svf_low: f32,
    crowd_svf_band: f32,
    pan: f32,
}

impl ArenaHornVoice {
    const INACTIVE: Self = Self {
        active: false,
        is_buzzer: false,
        elapsed_samples: 0,
        duration_samples: 1,
        phases: [0.0; 4],
        freqs: [146.8, 185.0, 220.0, 73.4],
        lp_state: 0.0,
        crowd_svf_low: 0.0,
        crowd_svf_band: 0.0,
        pan: 0.0,
    };

    fn trigger_goal_horn(&mut self, pan: f32) {
        self.active = true;
        self.is_buzzer = false;
        self.elapsed_samples = 0;
        self.duration_samples = (0.95 * SAMPLE_RATE) as u32;
        self.phases = [0.0; 4];
        // Rich hockey arena brass foghorn chord (D3 + F#3 + A3 + sub D2)
        self.freqs = [146.83, 185.00, 220.00, 73.42];
        self.lp_state = 0.0;
        self.crowd_svf_low = 0.0;
        self.crowd_svf_band = 0.0;
        self.pan = pan.clamp(-0.6, 0.6);
    }

    fn trigger_buzzer(&mut self) {
        self.active = true;
        self.is_buzzer = true;
        self.elapsed_samples = 0;
        self.duration_samples = (0.85 * SAMPLE_RATE) as u32;
        self.phases = [0.0; 4];
        // Gritty detuned end-of-period hockey arena buzzer
        self.freqs = [110.0, 116.5, 220.0, 233.0];
        self.lp_state = 0.0;
        self.crowd_svf_low = 0.0;
        self.crowd_svf_band = 0.0;
        self.pan = 0.0;
    }

    fn next_sample(&mut self, noise: f32) -> (f32, f32) {
        if !self.active {
            return (0.0, 0.0);
        }
        self.elapsed_samples += 1;
        if self.elapsed_samples >= self.duration_samples {
            self.active = false;
            return (0.0, 0.0);
        }

        let t = self.elapsed_samples as f32 / self.duration_samples as f32;
        let attack = (t / 0.03).clamp(0.0, 1.0);
        let release = ((1.0 - t) / 0.28).clamp(0.0, 1.0);
        let env = attack * release;

        let mut osc_sum = 0.0_f32;
        for i in 0..4 {
            self.phases[i] = (self.phases[i] + self.freqs[i] / SAMPLE_RATE) % 1.0;
            let saw = self.phases[i] * 2.0 - 1.0;
            let weight = if i == 3 { 0.18 } else { 0.27 };
            osc_sum += saw * weight;
        }

        let cutoff = if self.is_buzzer { 720.0 } else { 980.0 };
        let lp_a = (TAU * cutoff / SAMPLE_RATE).clamp(0.01, 0.45);
        self.lp_state += (osc_sum - self.lp_state) * lp_a;

        let mut mono = self.lp_state * env * (if self.is_buzzer { 0.42 } else { 0.36 });

        if !self.is_buzzer {
            // Subtle arena crowd/air cheer swell rising & fading behind the goal horn
            let crowd_env = (t / 0.15).clamp(0.0, 1.0) * ((1.0 - t) / 0.45).clamp(0.0, 1.0);
            let f = 2.0 * (PI * 1150.0 / SAMPLE_RATE).sin();
            let high = noise - self.crowd_svf_low - 0.55 * self.crowd_svf_band;
            self.crowd_svf_band = (self.crowd_svf_band + f * high).clamp(-3.0, 3.0);
            self.crowd_svf_low = (self.crowd_svf_low + f * self.crowd_svf_band).clamp(-3.0, 3.0);
            mono += self.crowd_svf_band * crowd_env * 0.16;
        }

        let left_gain = ((1.0 - self.pan) * 0.5).sqrt();
        let right_gain = ((1.0 + self.pan) * 0.5).sqrt();
        (mono * left_gain, mono * right_gain)
    }
}

/// Spatial stereo air-table puck glide swoosh modulated by puck speed & X pan.
#[derive(Debug, Clone, Copy)]
struct PuckGlideChannel {
    target_speed: f32,
    smooth_speed: f32,
    target_pan: f32,
    smooth_pan: f32,
    svf_low: f32,
    svf_band: f32,
}

impl PuckGlideChannel {
    fn new() -> Self {
        Self {
            target_speed: 0.0,
            smooth_speed: 0.0,
            target_pan: 0.0,
            smooth_pan: 0.0,
            svf_low: 0.0,
            svf_band: 0.0,
        }
    }

    fn set_state(&mut self, speed: f32, pan: f32) {
        self.target_speed = speed.clamp(0.0, 3.6);
        self.target_pan = pan.clamp(-1.0, 1.0);
    }

    fn next_sample(&mut self, noise: f32) -> (f32, f32) {
        let alpha = 1.0 - (-1.0 / (0.025 * SAMPLE_RATE)).exp();
        self.smooth_speed += (self.target_speed - self.smooth_speed) * alpha;
        self.smooth_pan += (self.target_pan - self.smooth_pan) * alpha;

        let norm = ((self.smooth_speed - 0.95) / 2.25).clamp(0.0, 1.0);
        if norm < 1e-4 {
            self.svf_low *= 0.995;
            self.svf_band *= 0.995;
            return (0.0, 0.0);
        }

        let cutoff = (900.0 + norm * 1700.0).min(SAMPLE_RATE * 0.22);
        let f = 2.0 * (PI * cutoff / SAMPLE_RATE).sin();
        let q_damp = 0.24 + (1.0 - norm) * 0.25;
        let high = noise - self.svf_low - q_damp * self.svf_band;
        self.svf_band = (self.svf_band + f * high).clamp(-3.0, 3.0);
        self.svf_low = (self.svf_low + f * self.svf_band).clamp(-3.0, 3.0);

        let mono = self.svf_band * (norm * norm * 0.14);
        let left_gain = ((1.0 - self.smooth_pan) * 0.5).sqrt();
        let right_gain = ((1.0 + self.smooth_pan) * 0.5).sqrt();
        (mono * left_gain, mono * right_gain)
    }
}

/// Pure-Rust real-time DSP synthesizer (zero heap allocations in `render_interleaved_i16`).
pub struct SynthEngine {
    voices: [ModalVoice; MAX_VOICES],
    next_voice: usize,
    naval_voices: [NavalVoice; MAX_NAVAL_VOICES],
    next_naval_voice: usize,
    sweep_voices: [PitchSweepVoice; MAX_SWEEP_VOICES],
    next_sweep_voice: usize,
    arena_horn: ArenaHornVoice,
    left_whoosh: WhooshChannel,
    right_whoosh: WhooshChannel,
    puck_glide: PuckGlideChannel,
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
            naval_voices: [NavalVoice::INACTIVE; MAX_NAVAL_VOICES],
            next_naval_voice: 0,
            sweep_voices: [PitchSweepVoice::INACTIVE; MAX_SWEEP_VOICES],
            next_sweep_voice: 0,
            arena_horn: ArenaHornVoice::INACTIVE,
            left_whoosh: WhooshChannel::new(-0.55),
            right_whoosh: WhooshChannel::new(0.55),
            puck_glide: PuckGlideChannel::new(),
            engine: EngineChannel::new(),
            rng_state: 0x1234_5678,
        }
    }

    pub fn handle_command(&mut self, cmd: AudioCommand) {
        match cmd {
            AudioCommand::PuckMalletImpact { intensity, pan } => {
                let jitter = 0.94 + self.next_unit_f32() * 0.12;
                let freq = (520.0 + intensity * 280.0) * jitter;
                self.alloc_voice()
                    .trigger_metallic(freq, intensity, pan, 0.26);
                if intensity > 0.72 {
                    self.alloc_sweep_voice().trigger_power_boom(intensity, pan);
                }
            }
            AudioCommand::PuckRailImpact { intensity, pan } => {
                let jitter = 0.95 + self.next_unit_f32() * 0.10;
                let freq = (340.0 + intensity * 140.0) * jitter;
                self.alloc_voice()
                    .trigger_metallic(freq, intensity * 0.85, pan, 0.13);
            }
            AudioCommand::PuckPostImpact { intensity, pan } => {
                let jitter = 0.97 + self.next_unit_f32() * 0.06;
                let freq = (860.0 + intensity * 140.0) * jitter;
                self.alloc_voice()
                    .trigger_metallic(freq, (intensity * 1.05).min(1.0), pan, 0.42);
            }
            AudioCommand::PuckObstacleImpact {
                intensity,
                pan,
                shape,
            } => {
                let jitter = 0.94 + self.next_unit_f32() * 0.12;
                match shape {
                    ObstacleShape::Circle => {
                        self.alloc_sweep_voice().trigger_boing(intensity, pan);
                        self.alloc_voice().trigger_metallic(
                            740.0 * jitter,
                            intensity * 0.75,
                            pan,
                            0.14,
                        );
                    }
                    ObstacleShape::Square => {
                        let freq = (420.0 + intensity * 110.0) * jitter;
                        self.alloc_voice()
                            .trigger_metallic(freq, intensity * 0.92, pan, 0.09);
                    }
                    ObstacleShape::Triangle => {
                        let freq = (1120.0 + intensity * 260.0) * jitter;
                        self.alloc_voice()
                            .trigger_metallic(freq, intensity * 0.88, pan, 0.28);
                    }
                }
            }
            AudioCommand::GoalScored { side } => {
                let pan = match side {
                    Side::Left => -0.35,
                    Side::Right => 0.35,
                };
                self.arena_horn.trigger_goal_horn(pan);
                self.alloc_voice().trigger_chime(523.25, pan);
                self.alloc_voice().trigger_chime(659.25, 0.0);
                self.alloc_voice().trigger_chime(783.99, -pan);
            }
            AudioCommand::PuckDrop => {
                self.alloc_voice().trigger_metallic(920.0, 0.38, 0.0, 0.08);
                self.alloc_voice().trigger_metallic(1380.0, 0.24, 0.0, 0.06);
            }
            AudioCommand::CountdownTick { urgent } => {
                let freq = if urgent { 987.77 } else { 659.25 };
                self.alloc_sweep_voice().trigger_pip(freq);
            }
            AudioCommand::AirHockeyBuzzer => {
                self.arena_horn.trigger_buzzer();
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
            AudioCommand::PuckGlide { speed, pan } => {
                self.puck_glide.set_state(speed, pan);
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
            AudioCommand::CannonFire { pan } => {
                self.alloc_naval_voice().trigger_cannon(pan);
            }
            AudioCommand::WaterSplash { pan } => {
                self.alloc_naval_voice().trigger_splash(pan);
            }
            AudioCommand::ShipHit { pan } => {
                self.alloc_naval_voice().trigger_explosion(pan, false);
                self.alloc_voice().trigger_metallic(240.0, 0.72, pan, 0.20);
            }
            AudioCommand::ShipSunk { pan } => {
                self.alloc_naval_voice().trigger_explosion(pan, true);
                self.alloc_voice().trigger_chime(220.0, pan);
            }
            AudioCommand::PlacementClick => {
                self.alloc_naval_voice().trigger_sonar_click();
            }
            AudioCommand::SilenceContinuous => {
                self.left_whoosh.set_speed(0.0);
                self.right_whoosh.set_speed(0.0);
                self.puck_glide.set_state(0.0, 0.0);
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

            for nv in &mut self.naval_voices {
                if nv.active {
                    let (vl, vr) = nv.next_sample(noise);
                    l += vl;
                    r += vr;
                }
            }

            for sv in &mut self.sweep_voices {
                if sv.active {
                    let (vl, vr) = sv.next_sample(noise);
                    l += vl;
                    r += vr;
                }
            }

            if self.arena_horn.active {
                let (hl, hr) = self.arena_horn.next_sample(noise);
                l += hl;
                r += hr;
            }

            let (wl, wr) = self.left_whoosh.next_sample(noise);
            l += wl;
            r += wr;
            let (wl2, wr2) = self.right_whoosh.next_sample(noise);
            l += wl2;
            r += wr2;
            let (gl, gr) = self.puck_glide.next_sample(noise);
            l += gl;
            r += gr;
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

    fn alloc_naval_voice(&mut self) -> &mut NavalVoice {
        let idx = self.next_naval_voice % MAX_NAVAL_VOICES;
        self.next_naval_voice = self.next_naval_voice.wrapping_add(1);
        &mut self.naval_voices[idx]
    }

    fn alloc_sweep_voice(&mut self) -> &mut PitchSweepVoice {
        let idx = self.next_sweep_voice % MAX_SWEEP_VOICES;
        self.next_sweep_voice = self.next_sweep_voice.wrapping_add(1);
        &mut self.sweep_voices[idx]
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

    #[test]
    fn battleship_audio_cues_produce_bounded_signal() {
        let mut synth = SynthEngine::new();
        for cmd in [
            AudioCommand::PlacementClick,
            AudioCommand::CannonFire { pan: -0.4 },
            AudioCommand::WaterSplash { pan: 0.4 },
            AudioCommand::ShipHit { pan: 0.4 },
            AudioCommand::ShipSunk { pan: -0.4 },
        ] {
            synth.handle_command(cmd);
            let mut buf = vec![0.0_f32; 2048];
            synth.render_stereo_f32(&mut buf);
            assert!(buf.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
            assert!(rms(&buf) > 0.01, "expected audible output for {:?}", cmd);
        }
    }

    #[test]
    fn air_hockey_enhanced_sfx_produce_bounded_audible_signal() {
        let mut synth = SynthEngine::new();
        for cmd in [
            AudioCommand::PuckMalletImpact {
                intensity: 0.95,
                pan: -0.2,
            },
            AudioCommand::PuckPostImpact {
                intensity: 0.85,
                pan: 1.0,
            },
            AudioCommand::PuckObstacleImpact {
                intensity: 0.8,
                pan: 0.0,
                shape: ObstacleShape::Circle,
            },
            AudioCommand::PuckObstacleImpact {
                intensity: 0.8,
                pan: 0.0,
                shape: ObstacleShape::Square,
            },
            AudioCommand::PuckObstacleImpact {
                intensity: 0.8,
                pan: 0.0,
                shape: ObstacleShape::Triangle,
            },
            AudioCommand::GoalScored { side: Side::Left },
            AudioCommand::PuckDrop,
            AudioCommand::CountdownTick { urgent: true },
            AudioCommand::AirHockeyBuzzer,
        ] {
            synth.handle_command(cmd);
            let mut buf = vec![0.0_f32; 4096];
            synth.render_stereo_f32(&mut buf);
            assert!(buf.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
            assert!(rms(&buf) > 0.01, "expected audible output for {:?}", cmd);
        }

        // Spatial puck glide responds to speed and silences cleanly
        let mut glide_synth = SynthEngine::new();
        glide_synth.handle_command(AudioCommand::PuckGlide {
            speed: 2.8,
            pan: 0.7,
        });
        let mut warmup = vec![0.0_f32; 4096];
        let mut moving = vec![0.0_f32; 2048];
        glide_synth.render_stereo_f32(&mut warmup);
        glide_synth.render_stereo_f32(&mut moving);
        assert!(moving.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(rms(&moving) > 0.005, "fast puck glide should be audible");

        glide_synth.handle_command(AudioCommand::SilenceContinuous);
        let mut drain = vec![0.0_f32; 16_000];
        let mut silent = vec![0.0_f32; 1024];
        glide_synth.render_stereo_f32(&mut drain);
        glide_synth.render_stereo_f32(&mut silent);
        assert!(
            rms(&silent) < 1e-3,
            "SilenceContinuous should quiet puck glide"
        );
    }
}
