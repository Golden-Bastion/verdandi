//! The sequencer: steps through the loop, asks the composer for a new plan each loop, and drives
//! the synth. Engine-agnostic: call `render_interleaved` from any audio callback.
//!
//! Game code talks to the audio thread through `MusicShared` (lock-free atomics only).

use std::f32::consts::TAU;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::sync::Arc;
use std::time::Duration;

use crate::composer::{Composer, Layer, LayerAction, LoopPlan, STEPS_PER_BAR, STEPS_PER_LOOP};
use crate::preset::{MusicPace, MusicPreset};
use crate::sfz::{SfzInstrument, SfzSampler};
use crate::synth::{Synth, Timbre};
use crate::theory::{ScaleKind, Theme, ThemeOverrides, NOTE_NAMES};

/// A short synthesized cue for a reusable game event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum MusicStinger {
    CombatStart = 1,
    Victory = 2,
    BossReveal = 3,
    Transition = 4,
    /// A low, descending cue for a definitive defeat.
    Defeat = 5,
    /// A restrained, descending cue for a tactical withdrawal.
    Retreat = 6,
}
impl MusicStinger {
    fn from_request(value: u32) -> Option<Self> {
        match value {
            1 => Some(Self::CombatStart),
            2 => Some(Self::Victory),
            3 => Some(Self::BossReveal),
            4 => Some(Self::Transition),
            5 => Some(Self::Defeat),
            6 => Some(Self::Retreat),
            _ => None,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct StingerNote {
    step: u8,
    degree: i8,
    octave: i8,
    velocity: f32,
    length_steps: u8,
}
fn stinger_notes(kind: MusicStinger) -> &'static [StingerNote] {
    use MusicStinger::*;
    match kind {
        CombatStart => &[
            StingerNote {
                step: 0,
                degree: 0,
                octave: 1,
                velocity: 0.85,
                length_steps: 2,
            },
            StingerNote {
                step: 2,
                degree: 2,
                octave: 1,
                velocity: 0.72,
                length_steps: 2,
            },
            StingerNote {
                step: 4,
                degree: 4,
                octave: 1,
                velocity: 0.8,
                length_steps: 4,
            },
            StingerNote {
                step: 8,
                degree: 6,
                octave: 1,
                velocity: 0.95,
                length_steps: 5,
            },
        ],
        Victory => &[
            StingerNote {
                step: 0,
                degree: 0,
                octave: 1,
                velocity: 0.72,
                length_steps: 3,
            },
            StingerNote {
                step: 0,
                degree: 2,
                octave: 1,
                velocity: 0.62,
                length_steps: 3,
            },
            StingerNote {
                step: 0,
                degree: 4,
                octave: 1,
                velocity: 0.62,
                length_steps: 3,
            },
            StingerNote {
                step: 4,
                degree: 4,
                octave: 1,
                velocity: 0.78,
                length_steps: 2,
            },
            StingerNote {
                step: 6,
                degree: 5,
                octave: 1,
                velocity: 0.82,
                length_steps: 2,
            },
            StingerNote {
                step: 8,
                degree: 6,
                octave: 1,
                velocity: 0.92,
                length_steps: 3,
            },
            StingerNote {
                step: 12,
                degree: 0,
                octave: 2,
                velocity: 0.95,
                length_steps: 5,
            },
        ],
        BossReveal => &[
            StingerNote {
                step: 0,
                degree: 0,
                octave: 0,
                velocity: 0.95,
                length_steps: 4,
            },
            StingerNote {
                step: 4,
                degree: 0,
                octave: 1,
                velocity: 0.82,
                length_steps: 3,
            },
            StingerNote {
                step: 7,
                degree: 2,
                octave: 1,
                velocity: 0.84,
                length_steps: 3,
            },
            StingerNote {
                step: 10,
                degree: 4,
                octave: 1,
                velocity: 0.9,
                length_steps: 6,
            },
        ],
        Transition => &[
            StingerNote {
                step: 0,
                degree: 0,
                octave: 1,
                velocity: 0.65,
                length_steps: 3,
            },
            StingerNote {
                step: 4,
                degree: 2,
                octave: 1,
                velocity: 0.58,
                length_steps: 3,
            },
            StingerNote {
                step: 8,
                degree: 4,
                octave: 1,
                velocity: 0.62,
                length_steps: 5,
            },
        ],
        // A low descending phrase that settles on the tonic without a triumphant cadence.
        Defeat => &[
            StingerNote {
                step: 0,
                degree: 4,
                octave: 0,
                velocity: 0.76,
                length_steps: 4,
            },
            StingerNote {
                step: 4,
                degree: 3,
                octave: 0,
                velocity: 0.68,
                length_steps: 4,
            },
            StingerNote {
                step: 8,
                degree: 2,
                octave: 0,
                velocity: 0.62,
                length_steps: 4,
            },
            StingerNote {
                step: 12,
                degree: 0,
                octave: 0,
                velocity: 0.56,
                length_steps: 6,
            },
        ],
        // A lighter, more spacious descent that leaves the phrase open for the continuing track.
        Retreat => &[
            StingerNote {
                step: 0,
                degree: 5,
                octave: 1,
                velocity: 0.62,
                length_steps: 2,
            },
            StingerNote {
                step: 3,
                degree: 4,
                octave: 1,
                velocity: 0.56,
                length_steps: 3,
            },
            StingerNote {
                step: 6,
                degree: 3,
                octave: 1,
                velocity: 0.52,
                length_steps: 3,
            },
            StingerNote {
                step: 10,
                degree: 2,
                octave: 1,
                velocity: 0.48,
                length_steps: 3,
            },
            StingerNote {
                step: 14,
                degree: 1,
                octave: 1,
                velocity: 0.44,
                length_steps: 4,
            },
        ],
    }
}
/// Optional user-provided sample instruments, assigned to composition layers.
/// Instruments are loaded and decoded by the caller before constructing the audio engine.
#[derive(Clone, Debug)]
pub struct InstrumentConfig {
    sfz_by_layer: [Option<Arc<SfzInstrument>>; Layer::COUNT],
}

impl InstrumentConfig {
    pub fn set_sfz(&mut self, layer: Layer, instrument: Arc<SfzInstrument>) {
        self.sfz_by_layer[layer.index()] = Some(instrument);
    }

    pub fn clear(&mut self, layer: Layer) {
        self.sfz_by_layer[layer.index()] = None;
    }

    pub fn sfz(&self, layer: Layer) -> Option<&Arc<SfzInstrument>> {
        self.sfz_by_layer[layer.index()].as_ref()
    }
}

impl Default for InstrumentConfig {
    fn default() -> Self {
        Self {
            sfz_by_layer: std::array::from_fn(|_| None),
        }
    }
}

#[derive(Clone, Debug)]
pub struct MusicConfig {
    pub seed: u64,
    /// Musical identity used for composition and synthesis.
    pub preset: MusicPreset,
    /// Fast mode increases tempo and rhythmic density for metal presets.
    pub pace: MusicPace,
    pub sample_rate: u32,
    /// Pin key / mode / tempo / progression instead of deriving them from the seed.
    pub theme: ThemeOverrides,
    /// Let intensity rise and fall on its own (layers fade in and out over `auto_intensity_period_loops`).
    pub auto_intensity: bool,
    pub auto_intensity_period_loops: u32,
    /// Manual intensity, used when `auto_intensity` is false.
    pub intensity: f32,
    pub layers_enabled: [bool; Layer::COUNT],
    /// Optional per-layer SFZ instruments. Unconfigured layers use the procedural synthesizer.
    pub instruments: InstrumentConfig,
}

impl Default for MusicConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            preset: MusicPreset::MythicAmbient,
            pace: MusicPace::Standard,
            sample_rate: 44_100,
            theme: ThemeOverrides::default(),
            auto_intensity: true,
            auto_intensity_period_loops: 8,
            intensity: 0.6,
            layers_enabled: [true; Layer::COUNT],
            instruments: InstrumentConfig::default(),
        }
    }
}

/// Snapshot of what the audio thread is doing, for UI / gameplay.
#[derive(Clone, Debug)]
pub struct MusicStatus {
    pub seed: u64,
    pub preset: MusicPreset,
    pub pace: MusicPace,
    pub loop_index: u64,
    pub step: u32,
    pub bpm: f32,
    pub intensity: f32,
    pub tonic: i32,
    pub scale: ScaleKind,
    pub actions: [LayerAction; Layer::COUNT],
    pub enabled: [bool; Layer::COUNT],
    pub audible: [bool; Layer::COUNT],
}

impl MusicStatus {
    pub fn key_name(&self) -> &'static str {
        NOTE_NAMES[self.tonic.rem_euclid(12) as usize]
    }
}

fn store_f32(a: &AtomicU32, v: f32) {
    a.store(v.to_bits(), Relaxed);
}

fn load_f32(a: &AtomicU32) -> f32 {
    f32::from_bits(a.load(Relaxed))
}

pub struct MusicShared {
    // game -> audio
    seed_request: AtomicU64,
    seed_pending: AtomicBool,
    preset_request: AtomicU32,
    preset_pending: AtomicBool,
    stinger_request: AtomicU32,
    stinger_pending: AtomicBool,
    layer_mask: AtomicU32,
    intensity: AtomicU32,
    auto_intensity: AtomicBool,
    playback_enabled: AtomicBool,
    muted: AtomicBool,
    target_gain: AtomicU32,
    gain_duration_ms: AtomicU64,
    gain_pending: AtomicBool,
    // audio -> game
    cur_seed: AtomicU64,
    loop_index: AtomicU64,
    step: AtomicU32,
    bpm: AtomicU32,
    eff_intensity: AtomicU32,
    tonic: AtomicU32,
    scale: AtomicU32,
    actions: AtomicU32,
    preset: AtomicU32,
    pace: AtomicU32,
}

impl MusicShared {
    pub fn new(cfg: &MusicConfig) -> Self {
        let mut mask = 0u32;
        for (i, on) in cfg.layers_enabled.iter().enumerate() {
            if *on {
                mask |= 1 << i;
            }
        }
        Self {
            seed_request: AtomicU64::new(cfg.seed),
            seed_pending: AtomicBool::new(false),
            preset_request: AtomicU32::new(encode_preset(cfg.preset, cfg.pace, false)),
            preset_pending: AtomicBool::new(false),
            stinger_request: AtomicU32::new(0),
            stinger_pending: AtomicBool::new(false),
            layer_mask: AtomicU32::new(mask),
            intensity: AtomicU32::new(cfg.intensity.clamp(0.0, 1.0).to_bits()),
            auto_intensity: AtomicBool::new(cfg.auto_intensity),
            playback_enabled: AtomicBool::new(true),
            muted: AtomicBool::new(false),
            target_gain: AtomicU32::new(1.0f32.to_bits()),
            gain_duration_ms: AtomicU64::new(0),
            gain_pending: AtomicBool::new(false),
            cur_seed: AtomicU64::new(cfg.seed),
            loop_index: AtomicU64::new(0),
            step: AtomicU32::new(0),
            bpm: AtomicU32::new(0.0f32.to_bits()),
            eff_intensity: AtomicU32::new(0.25f32.to_bits()),
            tonic: AtomicU32::new(36),
            scale: AtomicU32::new(0),
            actions: AtomicU32::new(0),
            preset: AtomicU32::new(cfg.preset.index() as u32),
            pace: AtomicU32::new(cfg.pace.index() as u32),
        }
    }

    /// Ask for a new seed. Takes effect at the next loop boundary so playback never glitches.
    pub fn request_seed(&self, seed: u64) {
        self.seed_request.store(seed, Relaxed);
        self.seed_pending.store(true, Release);
    }

    /// The seed that is playing, or the one queued to play next.
    pub fn target_seed(&self) -> u64 {
        if self.seed_pending.load(Acquire) {
            self.seed_request.load(Relaxed)
        } else {
            self.cur_seed.load(Relaxed)
        }
    }

    fn take_seed_request(&self) -> Option<u64> {
        if self.seed_pending.swap(false, Acquire) {
            Some(self.seed_request.load(Relaxed))
        } else {
            None
        }
    }

    /// Queue a preset change for the next bar, then crossfade over two seconds.
    pub fn request_preset(&self, preset: MusicPreset, pace: MusicPace) {
        self.preset_request
            .store(encode_preset(preset, pace, false), Relaxed);
        self.preset_pending.store(true, Release);
    }

    /// Start a preset crossfade as soon as the audio callback processes this request.
    pub fn request_preset_immediate(&self, preset: MusicPreset, pace: MusicPace) {
        self.preset_request
            .store(encode_preset(preset, pace, true), Relaxed);
        self.preset_pending.store(true, Release);
    }

    /// Request a stinger; the latest queued request wins.
    pub fn request_stinger(&self, stinger: MusicStinger) {
        self.stinger_request.store(stinger as u32, Relaxed);
        self.stinger_pending.store(true, Release);
    }
    fn take_stinger_request(&self) -> Option<MusicStinger> {
        if self.stinger_pending.swap(false, Acquire) {
            MusicStinger::from_request(self.stinger_request.load(Relaxed))
        } else {
            None
        }
    }
    fn take_preset_request(&self) -> Option<(MusicPreset, MusicPace, bool)> {
        if self.preset_pending.swap(false, Acquire) {
            Some(decode_preset(self.preset_request.load(Relaxed)))
        } else {
            None
        }
    }

    fn publish_preset(&self, preset: MusicPreset, pace: MusicPace) {
        self.preset.store(preset.index() as u32, Relaxed);
        self.pace.store(pace.index() as u32, Relaxed);
    }

    pub fn set_layer_enabled(&self, layer: Layer, on: bool) {
        let bit = 1u32 << layer.index();
        if on {
            self.layer_mask.fetch_or(bit, Relaxed);
        } else {
            self.layer_mask.fetch_and(!bit, Relaxed);
        }
    }

    pub fn layer_enabled(&self, layer: Layer) -> bool {
        self.layer_mask.load(Relaxed) & (1u32 << layer.index()) != 0
    }

    pub fn set_intensity(&self, v: f32) {
        store_f32(&self.intensity, v.clamp(0.0, 1.0));
    }

    pub fn intensity(&self) -> f32 {
        load_f32(&self.intensity)
    }

    /// Pause transport without advancing musical time or discarding synth state.
    pub fn pause(&self) {
        self.playback_enabled.store(false, Release);
    }

    /// Resume transport from the exact position at which it was paused.
    pub fn resume(&self) {
        self.playback_enabled.store(true, Release);
    }

    pub fn is_playing(&self) -> bool {
        self.playback_enabled.load(Acquire)
    }

    /// Mute music output without changing its requested gain or transport state.
    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Release);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Acquire)
    }

    /// Set master music gain immediately. Values are clamped to 0.0..=1.0.
    pub fn set_volume(&self, volume: f32) {
        self.request_gain(volume, 0);
    }

    /// The requested master music gain, including a fade that is still in progress.
    pub fn volume(&self) -> f32 {
        load_f32(&self.target_gain)
    }

    /// Fade master music gain linearly to `volume`. A new request replaces any active fade.
    pub fn fade_to(&self, volume: f32, duration: Duration) {
        let duration_ms = duration.as_millis().min(u128::from(u64::MAX)) as u64;
        self.request_gain(volume, duration_ms);
    }

    fn request_gain(&self, volume: f32, duration_ms: u64) {
        let volume = if volume.is_nan() {
            0.0
        } else {
            volume.clamp(0.0, 1.0)
        };
        store_f32(&self.target_gain, volume);
        self.gain_duration_ms.store(duration_ms, Relaxed);
        self.gain_pending.store(true, Release);
    }

    fn take_gain_request(&self) -> Option<(f32, u64)> {
        if self.gain_pending.swap(false, Acquire) {
            Some((
                load_f32(&self.target_gain),
                self.gain_duration_ms.load(Relaxed),
            ))
        } else {
            None
        }
    }

    pub fn set_auto_intensity(&self, on: bool) {
        self.auto_intensity.store(on, Relaxed);
    }

    pub fn auto_intensity(&self) -> bool {
        self.auto_intensity.load(Relaxed)
    }

    /// The intensity currently gating layers (auto curve or manual value).
    pub fn effective_intensity(&self) -> f32 {
        if self.auto_intensity() {
            load_f32(&self.eff_intensity)
        } else {
            self.intensity()
        }
    }

    pub fn status(&self) -> MusicStatus {
        let intensity = self.effective_intensity();
        let preset = MusicPreset::from_index(self.preset.load(Relaxed) as usize);
        let pace = MusicPace::from_index(self.pace.load(Relaxed) as usize);
        let bits = self.actions.load(Relaxed);
        let mut actions = [LayerAction::Regenerate; Layer::COUNT];
        let mut enabled = [false; Layer::COUNT];
        let mut audible = [false; Layer::COUNT];
        for layer in Layer::ALL {
            let i = layer.index();
            actions[i] = LayerAction::from_bits((bits >> (i * 2)) & 0b11);
            enabled[i] = self.layer_enabled(layer) && layer.used_by(preset);
            audible[i] = enabled[i] && intensity >= layer.threshold();
        }
        MusicStatus {
            seed: self.cur_seed.load(Relaxed),
            preset,
            pace,
            loop_index: self.loop_index.load(Relaxed),
            step: self.step.load(Relaxed),
            bpm: load_f32(&self.bpm),
            intensity,
            tonic: self.tonic.load(Relaxed) as i32,
            scale: ScaleKind::from_index(self.scale.load(Relaxed) as usize),
            actions,
            enabled,
            audible,
        }
    }
}

fn encode_preset(preset: MusicPreset, pace: MusicPace, immediate: bool) -> u32 {
    preset.index() as u32 | ((pace.index() as u32) << 2) | ((immediate as u32) << 3)
}

fn decode_preset(bits: u32) -> (MusicPreset, MusicPace, bool) {
    (
        MusicPreset::from_index((bits & 0b11) as usize),
        MusicPace::from_index(((bits >> 2) & 1) as usize),
        bits & (1 << 3) != 0,
    )
}

fn instrument_seed(seed: u64, layer_index: usize) -> u64 {
    seed ^ (layer_index as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

fn step_len_samples(bpm: f32, sample_rate: u32) -> f64 {
    60.0 / f64::from(bpm) / 4.0 * f64::from(sample_rate)
}

pub struct Engine {
    shared: Arc<MusicShared>,
    overrides: ThemeOverrides,
    period_loops: u32,
    sample_rate: u32,
    preset: MusicPreset,
    pace: MusicPace,
    synth: Synth,
    instruments: InstrumentConfig,
    sfz_samplers: [Option<SfzSampler>; Layer::COUNT],
    composer: Composer,
    plan: LoopPlan,
    step: u32,
    step_len: f64,
    countdown: f64,
    publish_status: bool,
    pending_preset: Option<(MusicPreset, MusicPace, bool)>,
    transition: Option<Box<Engine>>,
    transition_elapsed: u64,
    transition_frames: u64,
    stinger_synth: Synth,
    active_stinger: Option<MusicStinger>,
    stinger_step: u8,
    stinger_countdown: f64,
    current_gain: f32,
    fade_start_gain: f32,
    fade_target_gain: f32,
    fade_elapsed_frames: u64,
    fade_total_frames: u64,
}

impl Engine {
    pub fn new(shared: Arc<MusicShared>, cfg: &MusicConfig) -> Self {
        Self::new_inner(shared, cfg, true, true)
    }

    fn new_inner(
        shared: Arc<MusicShared>,
        cfg: &MusicConfig,
        publish_status: bool,
        consume_seed: bool,
    ) -> Self {
        let seed = if consume_seed {
            shared.take_seed_request().unwrap_or(cfg.seed)
        } else {
            cfg.seed
        };
        let theme = Theme::from_seed_for_preset(seed, &cfg.theme, cfg.preset, cfg.pace);
        let step_len = step_len_samples(theme.bpm, cfg.sample_rate);
        let stinger_bpm = theme.bpm;
        let synth = Synth::new(cfg.sample_rate, theme.bpm);
        let instruments = cfg.instruments.clone();
        let sfz_samplers = std::array::from_fn(|index| {
            instruments.sfz_by_layer[index].as_ref().map(|instrument| {
                SfzSampler::new(
                    Arc::clone(instrument),
                    cfg.sample_rate,
                    instrument_seed(seed, index),
                )
            })
        });
        let engine = Self {
            shared,
            overrides: cfg.theme.clone(),
            period_loops: cfg.auto_intensity_period_loops.max(2),
            sample_rate: cfg.sample_rate,
            preset: cfg.preset,
            pace: cfg.pace,
            synth,
            instruments,
            sfz_samplers,
            composer: Composer::with_preset(seed, theme, cfg.preset, cfg.pace),
            plan: LoopPlan::default(),
            step: 0,
            step_len,
            countdown: 0.0,
            publish_status,
            pending_preset: None,
            transition: None,
            transition_elapsed: 0,
            transition_frames: (f64::from(cfg.sample_rate) * 2.0).max(1.0) as u64,
            stinger_synth: Synth::new(cfg.sample_rate, stinger_bpm),
            active_stinger: None,
            stinger_step: 0,
            stinger_countdown: 0.0,
            current_gain: 1.0,
            fade_start_gain: 1.0,
            fade_target_gain: 1.0,
            fade_elapsed_frames: 0,
            fade_total_frames: 0,
        };
        if publish_status {
            engine.publish_theme();
        }
        engine
    }

    fn publish_theme(&self) {
        let theme = self.composer.theme();
        if self.publish_status {
            self.shared.cur_seed.store(self.composer.seed(), Relaxed);
            store_f32(&self.shared.bpm, theme.bpm);
            self.shared.tonic.store(theme.tonic as u32, Relaxed);
            self.shared.scale.store(theme.scale.index() as u32, Relaxed);
        }
    }

    fn begin_loop(&mut self) {
        if let Some(seed) = self.shared.take_seed_request() {
            let theme = Theme::from_seed_for_preset(seed, &self.overrides, self.preset, self.pace);
            self.synth.set_bpm(theme.bpm);
            self.step_len = step_len_samples(theme.bpm, self.sample_rate);
            self.composer = Composer::with_preset(seed, theme, self.preset, self.pace);
            for (index, sampler) in self.sfz_samplers.iter_mut().enumerate() {
                if let Some(sampler) = sampler {
                    sampler.set_seed(instrument_seed(seed, index));
                }
            }
            self.publish_theme();
        }

        let plan = self.composer.next_loop();

        // Auto intensity: a cosine swell so layers build up and fall away over `period_loops` loops.
        if self.publish_status {
            let period = u64::from(self.period_loops);
            let phase = (plan.loop_index % period) as f32 / period as f32;
            let swell = 0.5 - 0.5 * (TAU * phase).cos();
            store_f32(&self.shared.eff_intensity, 0.25 + 0.75 * swell);
        }

        let mut bits = 0u32;
        for layer in Layer::ALL {
            bits |= plan.actions[layer.index()].to_bits() << (layer.index() * 2);
        }
        if self.publish_status {
            self.shared.actions.store(bits, Relaxed);
            self.shared.loop_index.store(plan.loop_index, Relaxed);
        }
        self.plan = plan;
    }

    fn trigger_step(&mut self) {
        let step_secs = self.step_len as f32 / self.sample_rate as f32;
        let intensity = self.shared.effective_intensity();
        for layer in Layer::ALL {
            let audible = self.shared.layer_enabled(layer)
                && layer.used_by(self.preset)
                && intensity >= layer.threshold();
            if !audible {
                continue;
            }
            for ev in &self.plan.layers[layer.index()] {
                if ev.step == self.step {
                    let gate = ev.len as f32 * step_secs * 0.95;
                    let layer_index = layer.index();
                    let sampled = self.sfz_samplers[layer_index]
                        .as_mut()
                        .map(|sampler| sampler.note_on(ev.note, ev.vel, gate))
                        .unwrap_or(false);
                    if !sampled {
                        self.synth.note_on(ev.timbre, ev.note, ev.vel, gate);
                    }
                }
            }
        }
    }

    fn on_step(&mut self) {
        if self.step == 0 {
            self.begin_loop();
        }
        if self.publish_status {
            self.shared.step.store(self.step, Relaxed);
        }
        self.trigger_step();
        self.step += 1;
        if self.step >= STEPS_PER_LOOP {
            self.step = 0;
        }
    }

    fn begin_transition(&mut self, preset: MusicPreset, pace: MusicPace) {
        let cfg = MusicConfig {
            seed: self.composer.seed(),
            preset,
            pace,
            sample_rate: self.sample_rate,
            theme: self.overrides.clone(),
            auto_intensity: self.shared.auto_intensity(),
            auto_intensity_period_loops: self.period_loops,
            intensity: self.shared.intensity(),
            layers_enabled: std::array::from_fn(|i| {
                self.shared.layer_mask.load(Relaxed) & (1 << i) != 0
            }),
            instruments: self.instruments.clone(),
        };
        self.transition = Some(Box::new(Self::new_inner(
            self.shared.clone(),
            &cfg,
            false,
            false,
        )));
        self.transition_elapsed = 0;
        self.transition_frames = (f64::from(self.sample_rate) * 2.0).max(1.0) as u64;
    }

    fn swap_render_state(&mut self, other: &mut Engine) {
        std::mem::swap(&mut self.overrides, &mut other.overrides);
        std::mem::swap(&mut self.period_loops, &mut other.period_loops);
        std::mem::swap(&mut self.sample_rate, &mut other.sample_rate);
        std::mem::swap(&mut self.preset, &mut other.preset);
        std::mem::swap(&mut self.pace, &mut other.pace);
        std::mem::swap(&mut self.synth, &mut other.synth);
        std::mem::swap(&mut self.instruments, &mut other.instruments);
        std::mem::swap(&mut self.sfz_samplers, &mut other.sfz_samplers);
        std::mem::swap(&mut self.composer, &mut other.composer);
        std::mem::swap(&mut self.plan, &mut other.plan);
        std::mem::swap(&mut self.step, &mut other.step);
        std::mem::swap(&mut self.step_len, &mut other.step_len);
        std::mem::swap(&mut self.countdown, &mut other.countdown);
    }

    fn start_stinger(&mut self, kind: MusicStinger) {
        self.active_stinger = Some(kind);
        self.stinger_step = 0;
        self.stinger_countdown = 0.0;
    }
    fn render_stinger(&mut self) -> (f32, f32) {
        if let Some(kind) = self.active_stinger {
            if self.stinger_countdown <= 0.0 {
                for note in stinger_notes(kind)
                    .iter()
                    .filter(|note| note.step == self.stinger_step)
                {
                    let theme = self.composer.theme();
                    let degree = note.degree.rem_euclid(7) as usize;
                    let midi = (theme.tonic
                        + theme.scale.intervals()[degree]
                        + i32::from(note.octave) * 12)
                        .clamp(24, 108) as u8;
                    let step_secs = 60.0 / theme.bpm / 4.0;
                    self.stinger_synth.note_on(
                        Timbre::Bell,
                        midi,
                        note.velocity,
                        step_secs * f32::from(note.length_steps),
                    );
                }
                self.stinger_step += 1;
                if self.stinger_step >= 18 {
                    self.active_stinger = None;
                }
                self.stinger_countdown += self.step_len;
            }
            self.stinger_countdown -= 1.0;
        }
        self.stinger_synth.render_frame()
    }
    fn apply_gain(&mut self, mut output: (f32, f32)) -> (f32, f32) {
        if self.publish_status {
            if let Some((target, duration_ms)) = self.shared.take_gain_request() {
                self.fade_start_gain = self.current_gain;
                self.fade_target_gain = target;
                self.fade_elapsed_frames = 0;
                self.fade_total_frames =
                    duration_ms.saturating_mul(u64::from(self.sample_rate)) / 1_000;
                if self.fade_total_frames == 0 {
                    self.current_gain = target;
                }
            }
            if self.fade_total_frames > 0 {
                self.fade_elapsed_frames = self.fade_elapsed_frames.saturating_add(1);
                let progress = (self.fade_elapsed_frames as f32 / self.fade_total_frames as f32)
                    .clamp(0.0, 1.0);
                self.current_gain = self.fade_start_gain
                    + (self.fade_target_gain - self.fade_start_gain) * progress;
                if self.fade_elapsed_frames >= self.fade_total_frames {
                    self.current_gain = self.fade_target_gain;
                    self.fade_total_frames = 0;
                }
            }
            let gain = if self.shared.is_muted() {
                0.0
            } else {
                self.current_gain
            };
            output.0 *= gain;
            output.1 *= gain;
        }
        output
    }

    pub fn render_frame(&mut self) -> (f32, f32) {
        if !self.shared.is_playing() {
            return (0.0, 0.0);
        }
        if self.publish_status {
            if let Some(stinger) = self.shared.take_stinger_request() {
                self.start_stinger(stinger);
            }
            if let Some(request) = self.shared.take_preset_request() {
                self.pending_preset = Some(request);
            }
            if self.transition.is_none() {
                #[allow(clippy::manual_is_multiple_of)]
                let ready = self
                    .pending_preset
                    .map(|(_, _, immediate)| {
                        immediate || (self.countdown <= 0.0 && self.step % STEPS_PER_BAR == 0)
                    })
                    .unwrap_or(false);
                if ready {
                    if let Some((preset, pace, _)) = self.pending_preset.take() {
                        if preset != self.preset || pace != self.pace {
                            self.begin_transition(preset, pace);
                        }
                    }
                }
            }
        }
        if self.countdown <= 0.0 {
            self.on_step();
            self.countdown += self.step_len;
        }
        self.countdown -= 1.0;
        let mut outgoing = self.synth.render_frame();
        for sampler in self.sfz_samplers.iter_mut().flatten() {
            let (left, right) = sampler.render_frame();
            outgoing.0 += left;
            outgoing.1 += right;
        }
        let stinger = self.render_stinger();
        outgoing.0 = (outgoing.0 + stinger.0 * 0.55).tanh();
        outgoing.1 = (outgoing.1 + stinger.1 * 0.55).tanh();
        let output = if let Some(incoming) = self.transition.as_mut() {
            let target = incoming.render_frame();
            let t =
                (self.transition_elapsed as f32 / self.transition_frames as f32).clamp(0.0, 1.0);
            let mixed = (
                outgoing.0 * (1.0 - t) + target.0 * t,
                outgoing.1 * (1.0 - t) + target.1 * t,
            );
            self.transition_elapsed += 1;
            if self.transition_elapsed >= self.transition_frames {
                let mut incoming = *self.transition.take().expect("transition exists");
                self.swap_render_state(&mut incoming);
                self.shared.publish_preset(self.preset, self.pace);
                self.publish_theme();
            }
            mixed
        } else {
            outgoing
        };
        self.apply_gain(output)
    }

    /// Fill `out` with interleaved stereo (L, R, L, R, ...) samples.
    pub fn render_interleaved(&mut self, out: &mut [f32]) {
        #[allow(clippy::chunks_exact_to_as_chunks)]
        for frame in out.chunks_exact_mut(2) {
            let (l, r) = self.render_frame();
            frame[0] = l;
            frame[1] = r;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(seed: u64, frames: usize) -> Vec<f32> {
        let cfg = MusicConfig {
            seed,
            ..Default::default()
        };
        let shared = Arc::new(MusicShared::new(&cfg));
        let mut engine = Engine::new(shared, &cfg);
        let mut out = vec![0.0; frames * 2];
        engine.render_interleaved(&mut out);
        out
    }

    #[test]
    fn deterministic_for_a_seed() {
        assert_eq!(render(3, 44_100), render(3, 44_100));
    }

    #[test]
    fn different_seeds_sound_different() {
        assert_ne!(render(3, 44_100 * 2), render(4, 44_100 * 2));
    }

    #[test]
    fn produces_bounded_audible_output() {
        let out = render(3, 44_100 * 3);
        assert!(out.iter().any(|s| s.abs() > 0.01));
        assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
    }

    fn render_with_stinger(kind: MusicStinger) -> Vec<f32> {
        let cfg = MusicConfig {
            seed: 44,
            ..Default::default()
        };
        let shared = Arc::new(MusicShared::new(&cfg));
        let mut engine = Engine::new(shared.clone(), &cfg);
        shared.request_stinger(kind);
        let mut out = vec![0.0; 44_100 * 4];
        engine.render_interleaved(&mut out);
        out
    }

    #[test]
    fn stingers_are_deterministic_and_mix_over_the_track() {
        for kind in [
            MusicStinger::CombatStart,
            MusicStinger::Victory,
            MusicStinger::BossReveal,
            MusicStinger::Transition,
            MusicStinger::Defeat,
            MusicStinger::Retreat,
        ] {
            let first = render_with_stinger(kind);
            let second = render_with_stinger(kind);
            assert_eq!(first, second, "{kind:?} must render deterministically");
            assert!(first.iter().any(|sample| sample.abs() > 0.01));
            assert!(first
                .iter()
                .all(|sample| sample.is_finite() && sample.abs() <= 1.0));
        }
        assert_ne!(
            render_with_stinger(MusicStinger::Defeat),
            render_with_stinger(MusicStinger::Retreat)
        );
    }

    #[test]
    fn stinger_requests_decode_all_stable_discriminants() {
        for (value, expected) in [
            (1, MusicStinger::CombatStart),
            (2, MusicStinger::Victory),
            (3, MusicStinger::BossReveal),
            (4, MusicStinger::Transition),
            (5, MusicStinger::Defeat),
            (6, MusicStinger::Retreat),
        ] {
            assert_eq!(MusicStinger::from_request(value), Some(expected));
            assert_eq!(expected as u32, value);
        }
        assert_eq!(MusicStinger::from_request(0), None);
        assert_eq!(MusicStinger::from_request(7), None);
    }

    #[test]
    fn stinger_patterns_have_distinct_bounded_note_sequences() {
        for kind in [
            MusicStinger::CombatStart,
            MusicStinger::Victory,
            MusicStinger::BossReveal,
            MusicStinger::Transition,
            MusicStinger::Defeat,
            MusicStinger::Retreat,
        ] {
            let notes = stinger_notes(kind);
            assert!(!notes.is_empty());
            assert!(notes
                .iter()
                .all(|note| note.step < 18 && (0..=2).contains(&note.octave)));
        }
        assert_ne!(
            stinger_notes(MusicStinger::Defeat),
            stinger_notes(MusicStinger::Retreat)
        );
        assert_eq!(
            stinger_notes(MusicStinger::Defeat).last().unwrap().degree,
            0
        );
        assert_eq!(
            stinger_notes(MusicStinger::Retreat).last().unwrap().degree,
            1
        );
    }

    #[test]
    fn a_new_stinger_replaces_the_active_pattern() {
        let cfg = MusicConfig::default();
        let shared = Arc::new(MusicShared::new(&cfg));
        let mut engine = Engine::new(shared.clone(), &cfg);
        shared.request_stinger(MusicStinger::Victory);
        engine.render_frame();
        assert_eq!(engine.active_stinger, Some(MusicStinger::Victory));
        for _ in 0..2_000 {
            engine.render_frame();
        }
        shared.request_stinger(MusicStinger::Defeat);
        engine.render_frame();
        assert_eq!(engine.active_stinger, Some(MusicStinger::Defeat));
        assert_eq!(engine.stinger_step, 1);
    }

    #[test]
    fn latest_queued_stinger_request_wins() {
        let cfg = MusicConfig::default();
        let shared = Arc::new(MusicShared::new(&cfg));
        let mut engine = Engine::new(shared.clone(), &cfg);
        shared.request_stinger(MusicStinger::Defeat);
        shared.request_stinger(MusicStinger::Retreat);
        engine.render_frame();
        assert_eq!(engine.active_stinger, Some(MusicStinger::Retreat));
    }

    #[test]
    fn pause_freezes_transport_and_outputs_silence() {
        let cfg = MusicConfig::default();
        let shared = Arc::new(MusicShared::new(&cfg));
        let mut engine = Engine::new(shared.clone(), &cfg);
        for _ in 0..128 {
            engine.render_frame();
        }
        let frames_to_next_step = engine.countdown.ceil() as usize + 1;
        shared.pause();
        let paused_status = shared.status();
        for _ in 0..4_096 {
            assert_eq!(engine.render_frame(), (0.0, 0.0));
        }
        assert_eq!(shared.status().step, paused_status.step);
        assert!(!shared.is_playing());
        shared.resume();
        for _ in 0..frames_to_next_step {
            engine.render_frame();
        }
        assert!(shared.is_playing());
        assert_ne!(shared.status().step, paused_status.step);
    }

    #[test]
    fn volume_is_clamped_and_fades_can_be_replaced() {
        let cfg = MusicConfig::default();
        let shared = Arc::new(MusicShared::new(&cfg));
        let mut engine = Engine::new(shared.clone(), &cfg);

        shared.set_volume(2.0);
        engine.render_frame();
        assert_eq!(shared.volume(), 1.0);
        assert_eq!(engine.current_gain, 1.0);
        shared.set_volume(f32::NAN);
        engine.render_frame();
        assert_eq!(shared.volume(), 0.0);
        assert_eq!(engine.current_gain, 0.0);
        shared.set_volume(1.0);
        engine.render_frame();

        shared.fade_to(-1.0, Duration::from_secs(1));
        for _ in 0..4_410 {
            engine.render_frame();
        }
        assert!(engine.current_gain > 0.0 && engine.current_gain < 1.0);

        let gain_at_replacement = engine.current_gain;
        shared.fade_to(0.5, Duration::from_millis(100));
        for _ in 0..4_410 {
            engine.render_frame();
        }
        assert!((engine.current_gain - 0.5).abs() < f32::EPSILON);
        assert!(gain_at_replacement > 0.0);
        assert_eq!(shared.volume(), 0.5);

        shared.set_volume(0.25);
        engine.render_frame();
        assert_eq!(engine.current_gain, 0.25);
    }

    #[test]
    fn music_bus_mute_preserves_requested_gain() {
        let cfg = MusicConfig::default();
        let shared = Arc::new(MusicShared::new(&cfg));
        let mut engine = Engine::new(shared.clone(), &cfg);

        shared.set_volume(0.5);
        engine.apply_gain((0.4, -0.4));
        assert_eq!(engine.current_gain, 0.5);

        shared.set_muted(true);
        assert_eq!(engine.apply_gain((0.4, -0.4)), (0.0, 0.0));
        assert_eq!(engine.current_gain, 0.5);

        shared.set_muted(false);
        assert_eq!(engine.apply_gain((0.4, -0.4)), (0.2, -0.2));
    }

    #[test]
    fn reseed_request_is_consumed_at_loop_boundary() {
        let cfg = MusicConfig::default();
        let shared = Arc::new(MusicShared::new(&cfg));
        shared.request_seed(555);
        assert_eq!(shared.target_seed(), 555);
        let _engine = Engine::new(shared.clone(), &cfg); // picks the request up immediately
        assert_eq!(shared.status().seed, 555);
    }
}
