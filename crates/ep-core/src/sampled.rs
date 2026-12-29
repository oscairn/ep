// SPDX-License-Identifier: AGPL-3.0-or-later
//! Sampled waveform playback for `"sampled"` and `"hybrid"` electric piano models.

use crate::model::{KeyVoicing, Model};
use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::sync::Arc;
use alloc::vec::Vec;
use oscairn_sample_playback::simd::Vf;
use oscairn_sample_playback::stream::Streams;
use oscairn_sample_playback::view::GUARD_PRE;
use oscairn_sample_playback::{Heads, Hermite, Reader, SampleView, Window, PIECE};

/// Which backend an EP model uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Modeled,
    Hybrid,
    Sampled,
}

/// Largest playback step allowed by `SampleView`'s guard frames, in source frames per output frame.
const MAX_STEP: f32 = 32.0;
/// Envelope threshold (-100 dB) below which a sampled voice ends.
const SILENT: f32 = 1.0e-5;

/// One key/velocity region from an `.owf` waveform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SampleRegion {
    pub key_lo: u8,
    pub key_hi: u8,
    pub vel_lo: u8,
    pub vel_hi: u8,
    pub root: u8,
    pub transpose: i8,
    /// Fine tuning in cents.
    pub tune_cents: f32,
    /// Linear region gain.
    pub gain: f32,
    /// First frame played.
    pub start: u32,
    /// End frame (exclusive); 0 means end of sample.
    pub end: u32,
    pub loop_start: u32,
    pub loop_end: u32,
    pub looped: bool,
    /// Index into [`SampleBank::samples`].
    pub sample: u16,
}

/// Decoded (or head-preloaded + streamed) samples and key/velocity regions for a `"sampled"` or `"hybrid"` EP model.
#[derive(Clone)]
pub struct SampleBank {
    pub samples: Vec<SampleView>,
    pub regions: Vec<SampleRegion>,
    /// Overall gain of the sampled layer (0..=4, default 1.0).
    pub level: f32,
}

impl Default for SampleBank {
    fn default() -> SampleBank {
        SampleBank { samples: Vec::new(), regions: Vec::new(), level: 1.0 }
    }
}

impl SampleBank {
    /// Total bytes of unique PCM sample buffers held in RAM (heads and kept loop bodies).
    pub fn bytes(&self) -> u64 {
        let mut seen = BTreeSet::new();
        self.samples.iter().flat_map(SampleView::buffers).filter(|b| seen.insert(Arc::as_ptr(b) as usize)).map(|b| b.len() as u64 * 2).sum()
    }

    /// True when any region in this bank streams its sustain tail from disk.
    pub fn streams(&self) -> bool {
        self.samples.iter().any(SampleView::streams)
    }

    /// True if the region selected for `(midi_key, velocity)` streams from disk.
    pub fn region_streams(&self, midi_key: i16, velocity: f32) -> bool {
        let midi = midi_key.clamp(0, 127) as u8;
        let vel = ((velocity.clamp(0.0, 1.0) * 127.0) + 0.5) as i32;
        let vel = vel.clamp(1, 127) as u8;
        self.select(midi, vel).and_then(|r| self.samples.get(usize::from(r.sample))).is_some_and(SampleView::streams)
    }

    /// Selects the best region for `midi` (0..=127) and `vel` (1..=127).
    pub fn select(&self, midi: u8, vel: u8) -> Option<&SampleRegion> {
        if self.regions.is_empty() {
            return None;
        }
        if let Some(r) = self.regions.iter().find(|r| (r.key_lo..=r.key_hi).contains(&midi) && (r.vel_lo..=r.vel_hi).contains(&vel)) {
            return Some(r);
        }
        let vel_dist = |r: &SampleRegion| {
            if vel < r.vel_lo {
                u16::from(r.vel_lo - vel)
            } else if vel > r.vel_hi {
                u16::from(vel - r.vel_hi)
            } else {
                0
            }
        };
        if let Some(r) = self.regions.iter().filter(|r| (r.key_lo..=r.key_hi).contains(&midi)).min_by_key(|r| vel_dist(r)) {
            return Some(r);
        }
        let key_dist = |r: &SampleRegion| {
            if midi < r.key_lo {
                u16::from(r.key_lo - midi)
            } else if midi > r.key_hi {
                u16::from(midi - r.key_hi)
            } else {
                0
            }
        };
        self.regions.iter().min_by_key(|r| (key_dist(r), vel_dist(r)))
    }
}

/// A model ready for [`crate::Engine`]: physical parameters, backend kind, optional sample bank, and optional per-key voicing.
#[derive(Clone)]
pub struct LoadedModel {
    pub model: Model,
    pub source: SourceKind,
    pub samples: Option<SampleBank>,
    pub voicing: Option<Box<[KeyVoicing; 128]>>,
}

impl LoadedModel {
    pub fn modeled(model: Model) -> LoadedModel {
        LoadedModel { model, source: SourceKind::Modeled, samples: None, voicing: None }
    }

    pub fn sample_bytes(&self) -> u64 {
        self.samples.as_ref().map_or(0, SampleBank::bytes)
    }

    /// True when this model uses disk streaming for any of its sample regions.
    pub fn streams(&self) -> bool {
        self.samples.as_ref().is_some_and(SampleBank::streams)
    }

    pub fn key_voicing(&self, key: i16) -> KeyVoicing {
        self.voicing.as_deref().and_then(|table| table.get(usize::try_from(key).ok()?)).copied().unwrap_or(KeyVoicing::NEUTRAL)
    }
}

/// Per-voice sample playback state (fixed-size, zero heap allocations).
pub(crate) struct SamplePlay {
    pub active: bool,
    sample: u16,
    channels: u8,
    /// Source frames per 1x engine sample at pitch offset 0.
    base_step: f32,
    gain: f32,
    env: f32,
    /// Natural per-half-sample decay factor (for looped samples or shortened decay).
    half_decay: f32,
    /// Playback reader for streamed (or `Streams`-enabled) views.
    reader: Reader,
    /// 4-lane playback heads (lane 0 used by this voice, lanes 1..4 idle).
    heads: Heads<4>,
    /// True when playing through `reader` + `heads`; false for the zero-overhead RAM-only fallback.
    using_reader: bool,
    /// True when this voice currently holds a disk-streaming ring in `Streams`.
    streaming: bool,
    /// True when a streaming voice fell back to its RAM-preloaded head because all stream rings were temporarily busy.
    head_only: bool,
    /// RAM-only fallback cursor when no `Streams` pool is attached (or when playing the preloaded head only).
    frame: u32,
    frac: f32,
    end: u32,
    loop_start: u32,
    loop_end: u32,
    looped: bool,
}

impl SamplePlay {
    pub fn inactive() -> SamplePlay {
        SamplePlay {
            active: false,
            sample: 0,
            channels: 1,
            base_step: 1.0,
            gain: 0.0,
            env: 0.0,
            half_decay: 1.0,
            reader: Reader::default(),
            heads: Heads::default(),
            using_reader: false,
            streaming: false,
            head_only: false,
            frame: 0,
            frac: 0.0,
            end: 0,
            loop_start: 0,
            loop_end: 0,
            looped: false,
        }
    }

    /// True when this voice is actively streaming from disk through a `Streams` ring.
    pub fn is_streaming(&self) -> bool {
        self.active && self.streaming
    }

    /// Releases any active streaming ring and clears the reader.
    pub fn stop(&mut self, streams: Option<&mut Streams>) {
        if let Some(streams) = streams {
            self.reader.stop(streams);
        }
        self.reader = Reader::default();
        self.using_reader = false;
        self.streaming = false;
        self.head_only = false;
        self.active = false;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn trigger(
        &mut self,
        midi_key: i16,
        velocity: f32,
        decay_scale: f32,
        voicing: KeyVoicing,
        bank: &SampleBank,
        streams: Option<&mut Streams>,
        rate: f32,
    ) {
        let mut streams = streams;
        self.stop(streams.as_deref_mut());

        let midi = midi_key.clamp(0, 127) as u8;
        let vel = ((velocity.clamp(0.0, 1.0) * 127.0) + 0.5) as i32;
        let vel = vel.clamp(1, 127) as u8;
        let Some(region) = bank.select(midi, vel) else {
            return;
        };
        let Some(view) = bank.samples.get(usize::from(region.sample)) else {
            return;
        };
        let semitones = f32::from(midi) - f32::from(region.root) + f32::from(region.transpose) + (region.tune_cents + voicing.tune_cents) * 0.01;
        let pitch = libm::powf(2.0, semitones / 12.0);
        let base_step = (pitch * view.rate() / rate).clamp(0.01, MAX_STEP);

        let vel_norm = (f32::from(vel) / f32::from(region.vel_hi.max(1))).clamp(0.05, 1.0);
        let vel_gain = libm::powf(vel_norm, 1.4);
        let voicing_gain = if voicing.level_db == 0.0 { 1.0 } else { libm::powf(10.0, voicing.level_db / 20.0) };
        let gain = region.gain * vel_gain * bank.level * voicing_gain;

        let is_looped = view.looped().is_some() || region.looped;
        let half_decay = if decay_scale < 0.999 {
            let t60 = (8.0 * decay_scale).max(0.1);
            libm::expf(-1.5 * core::f32::consts::LN_10 / (t60 * rate))
        } else if is_looped {
            libm::expf(-1.5 * core::f32::consts::LN_10 / (12.0 * rate))
        } else {
            1.0
        };

        if let Some(streams) = streams {
            // SAFETY: `view` lives in `Engine::installed: Option<Box<LoadedModel>>`, which stays alive and in place
            // until all active sampled voices have faded out and called `stop` (clearing `self.reader`), and in
            // `Engine::reset` / `Engine::drop`.
            if let Some(reader) = unsafe { Reader::start(view, streams) } {
                self.heads.start(0);
                self.active = true;
                self.sample = region.sample;
                self.channels = view.channels();
                self.base_step = base_step;
                self.gain = gain;
                self.env = 1.0;
                self.half_decay = half_decay;
                self.reader = reader;
                self.using_reader = true;
                self.streaming = view.streams();
                self.head_only = false;
                return;
            }
            // All streaming rings are temporarily busy (e.g. a stolen voice is finishing its 4 ms fade or awaiting I/O
            // reclamation): play the RAM-preloaded attack head cleanly with a smooth end-of-head fade instead of silence.
            if view.head() == 0 {
                return;
            }
            let head = view.head();
            let start = region.start.min(head.saturating_sub(1));
            self.active = true;
            self.sample = region.sample;
            self.channels = view.channels();
            self.base_step = base_step;
            self.gain = gain;
            self.env = 1.0;
            self.half_decay = half_decay;
            self.using_reader = false;
            self.streaming = false;
            self.head_only = true;
            self.frame = start;
            self.frac = 0.0;
            self.end = head;
            self.loop_start = 0;
            self.loop_end = 0;
            self.looped = false;
            return;
        }

        // Without a `Streams` pool, only RAM-resident views can play.
        if view.streams() || view.head() < view.frames() {
            return;
        }
        let total = view.frames();
        let start = region.start.min(total.saturating_sub(1));
        let end = if region.end == 0 || region.end > total { total } else { region.end };
        let (looped, loop_start, loop_end) = match view.looped() {
            Some(l) => (true, l.start, l.end),
            None => (region.looped, region.loop_start, region.loop_end),
        };
        self.active = true;
        self.sample = region.sample;
        self.channels = view.channels();
        self.base_step = base_step;
        self.gain = gain;
        self.env = 1.0;
        self.half_decay = half_decay;
        self.using_reader = false;
        self.streaming = false;
        self.head_only = false;
        self.frame = start;
        self.frac = 0.0;
        self.end = end;
        self.loop_start = loop_start;
        self.loop_end = loop_end;
        self.looped = looped;
    }

    pub fn level(&self) -> f32 {
        if self.active {
            self.env * self.gain
        } else {
            0.0
        }
    }

    /// Adds 2x-oversampled audio into `x` (length = `2 * frames`), applying pitch bend and damper decay.
    /// Returns `true` if the stream fell behind (underrun), signaling the voice to fade out cleanly.
    pub fn add_2x(
        &mut self,
        x: &mut [f32],
        bank: &SampleBank,
        streams: Option<&mut Streams>,
        window: &mut Window,
        pitch_semitones: f32,
        half_damper: f32,
    ) -> bool {
        if !self.active {
            return false;
        }
        if self.using_reader {
            return self.add_2x_reader(x, streams, window, pitch_semitones, half_damper);
        }
        self.add_2x_ram(x, bank, pitch_semitones, half_damper);
        false
    }

    fn add_2x_reader(&mut self, x: &mut [f32], streams: Option<&mut Streams>, window: &mut Window, pitch_semitones: f32, half_damper: f32) -> bool {
        let Some(streams) = streams else {
            self.stop(None);
            return false;
        };
        let pitch_ratio = if pitch_semitones == 0.0 { 1.0 } else { libm::powf(2.0, pitch_semitones / 12.0) };
        let step = (0.5 * self.base_step * pitch_ratio).clamp(0.005, MAX_STEP);
        let damp = half_damper * self.half_decay;
        let mut late = false;

        for chunk in x.chunks_mut(PIECE) {
            let n = chunk.len();
            self.heads.set_step(0, f64::from(step), 0, true);
            if self.channels == 2 {
                let base = self.heads.feed::<Hermite, 2>(0, &mut self.reader, streams, n, window);
                let bases = [base, self.heads.idle::<2>(1), self.heads.idle::<2>(2), self.heads.idle::<2>(3)];
                let mut out = [[Vf::zero(); PIECE]; 2];
                // SAFETY: `bases` came from `feed`/`idle` immediately above with `Hermite`, `C = 2`, and `n <= PIECE`;
                // `window` is alive for this call and `0 + W <= 4`.
                unsafe { self.heads.fetch::<Hermite, 2>(0, n, &bases, || Vf::splat(1.0), &mut out) };
                for (s, dst) in chunk.iter_mut().enumerate() {
                    self.env *= damp;
                    if self.env < SILENT {
                        self.active = false;
                        break;
                    }
                    let mono = 0.5 * (out[0][s].to_array()[0] + out[1][s].to_array()[0]) * (1.0 / 32768.0);
                    *dst += mono * self.gain * self.env;
                }
            } else {
                let base = self.heads.feed::<Hermite, 1>(0, &mut self.reader, streams, n, window);
                let bases = [base, self.heads.idle::<1>(1), self.heads.idle::<1>(2), self.heads.idle::<1>(3)];
                let mut out = [[Vf::zero(); PIECE]; 1];
                // SAFETY: `bases` came from `feed`/`idle` immediately above with `Hermite`, `C = 1`, and `n <= PIECE`;
                // `window` is alive for this call and `0 + W <= 4`.
                unsafe { self.heads.fetch::<Hermite, 1>(0, n, &bases, || Vf::splat(1.0), &mut out) };
                for (s, dst) in chunk.iter_mut().enumerate() {
                    self.env *= damp;
                    if self.env < SILENT {
                        self.active = false;
                        break;
                    }
                    let mono = out[0][s].to_array()[0] * (1.0 / 32768.0);
                    *dst += mono * self.gain * self.env;
                }
            }
            if self.reader.late() {
                self.reader.give_up();
                late = true;
            }
            if !self.active || self.reader.ended() {
                self.stop(Some(streams));
                break;
            }
        }
        late
    }

    fn add_2x_ram(&mut self, x: &mut [f32], bank: &SampleBank, pitch_semitones: f32, half_damper: f32) {
        let Some(view) = bank.samples.get(usize::from(self.sample)) else {
            self.active = false;
            return;
        };
        let Some(data) = view.buffers().next() else {
            self.active = false;
            return;
        };
        let c = usize::from(view.channels());
        let total = if self.head_only { view.head() } else { view.frames() };
        let end = if self.end == 0 || self.end > total { total } else { self.end };
        let looped = !self.head_only && self.looped && self.loop_end > self.loop_start && self.loop_end <= end;
        let head_fade = if self.head_only { ((0.004 * view.rate()) as u32).clamp(1, end.max(1)) } else { 0 };
        let pitch_ratio = if pitch_semitones == 0.0 { 1.0 } else { libm::powf(2.0, pitch_semitones / 12.0) };
        let step = (0.5 * self.base_step * pitch_ratio).clamp(0.005, MAX_STEP);
        let damp = half_damper * self.half_decay;

        for dst in x.iter_mut() {
            if !looped && self.frame >= end {
                self.active = false;
                break;
            }
            self.env *= damp;
            if self.env < SILENT {
                self.active = false;
                break;
            }
            let at = |k: u32| -> f32 {
                let mut idx_f = self.frame + k;
                if looped && idx_f > self.loop_end {
                    idx_f = self.loop_start + 1 + (idx_f - self.loop_end - 1) % (self.loop_end - self.loop_start);
                }
                let idx = (GUARD_PRE as usize - 1 + idx_f as usize) * c;
                if c == 2 {
                    0.5 * (f32::from(data[idx]) + f32::from(data[idx + 1])) * (1.0 / 32768.0)
                } else {
                    f32::from(data[idx]) * (1.0 / 32768.0)
                }
            };
            let s = cubic([at(0), at(1), at(2), at(3)], self.frac);
            let tail_fade = if head_fade > 0 && end.saturating_sub(self.frame) < head_fade { (end - self.frame) as f32 / head_fade as f32 } else { 1.0 };
            *dst += s * self.gain * self.env * tail_fade;

            self.frac += step;
            let whole = self.frac as u32;
            self.frac -= whole as f32;
            self.frame += whole;
            if looped && self.frame >= self.loop_end {
                self.frame = self.loop_start + (self.frame - self.loop_end) % (self.loop_end - self.loop_start);
            }
        }
    }
}

#[inline]
fn cubic(y: [f32; 4], t: f32) -> f32 {
    let a = -0.5 * y[0] + 1.5 * y[1] - 1.5 * y[2] + 0.5 * y[3];
    let b = y[0] - 2.5 * y[1] + 2.0 * y[2] - 0.5 * y[3];
    let c = -0.5 * y[0] + 0.5 * y[2];
    ((a * t + b) * t + c) * t + y[1]
}
