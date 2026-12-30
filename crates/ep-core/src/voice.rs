// SPDX-License-Identifier: AGPL-3.0-or-later
//! One note: a hammer's push on a few damped modes, and the pickup's curve over how far they move.
//!
//! A mode is a rotating complex number that decays: its imaginary part is the displacement, its real part the
//! velocity. The hammer adds to the velocity over its contact time, so a strike starts smoothly and a repeated one
//! meets the part as it is then moving. The pickup is read at twice the sample rate.

use crate::model::{clavinet_comb, ClavinetPickup, KeyVoicing, Kind, Model, MODES};
use crate::sampled::{SampleBank, SamplePlay, SourceKind};
use crate::{Note, CHUNK};
use core::f32::consts::{LN_10, PI};
use libm::{cosf, expf, fabsf, powf, sinf};
use oscairn_sample_playback::stream::Streams;
use oscairn_sample_playback::Window;

const LANES: usize = 4;
const GROUPS: usize = MODES / LANES;
type Bank = [[f32; LANES]; GROUPS];
const ZERO: Bank = [[0.0; LANES]; GROUPS];
/// A voice whose displacement is under this (in pickup widths, -100 dB) has ended.
const SILENT: f32 = 1e-5;
/// The time a stolen or choked voice takes to fade, s.
const FADE: f32 = 0.004;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Free,
    Sounding,
    /// Stolen or choked: on its way out, and no longer the player's.
    Fading,
}

/// What a strike takes from the settings.
#[derive(Clone, Copy)]
pub struct Strike {
    pub velocity: f32,
    pub hardness: f32,
    pub bell: f32,
    pub decay: f32,
}

/// The pickup's position now: factors on the model's reach and offset.
#[derive(Clone, Copy, PartialEq)]
pub struct Pickup {
    pub reach: f32,
    pub offset: f32,
}

pub struct Voice {
    pub note: Note,
    pub state: State,
    pub held: bool,
    pub sostenuto: bool,
    /// Monotonic birth order (`Engine::next_order`), used to break ties toward the oldest voice when stealing.
    pub order: u64,
    /// Which settings its modes were made with (`Engine::stamp`): a strike with others needs a new voice.
    pub stamp: u32,
    /// The largest displacement its modes can reach now, in pickup widths.
    pub swing: f32,
    /// Per-note tuning offset in semitones (`CLAP_NOTE_EXPRESSION_TUNING`).
    pub note_tuning: f32,
    /// Per-note linear gain target (`CLAP_NOTE_EXPRESSION_VOLUME`).
    pub volume_target: f32,
    re: Bank,
    im: Bank,
    /// Base (unbent) frequency in Hz of each mode; 0.0 for unused modes.
    mode_hz: Bank,
    /// Undamped per-sample decay factor for each mode.
    mode_keep: Bank,
    /// A sample's rotation and decay: undamped, and with the damper where it is.
    free: [Bank; 2],
    turn: [Bank; 2],
    gain: Bank,
    /// The rotation to half a sample later, times the gain: undamped, and with the damper where it is.
    free_half: [Bank; 2],
    half: [Bank; 2],
    groups: usize,
    /// Current applied pitch offset in semitones (smoothed pitch bend + note tuning).
    pitch: f32,
    /// Current per-note linear gain.
    volume: f32,
    /// Player-perspective stereo pan gains (centered at Middle C so C4 sums identically on L and R).
    pan_l: f32,
    pan_r: f32,
    /// The hammer's push, a half sine: its last two samples, the factor to the next, and the samples left.
    push: [f32; 2],
    push_step: f32,
    push_left: usize,
    damper: f32,
    damp_rate: f32,
    reach: f32,
    offset: f32,
    last: f32,
    /// An electrostatic pickup's high-pass (factor and state); a factor of 0 is a magnetic pickup.
    leak: f32,
    heard: f32,
    scale: f32,
    fade: f32,
    fade_step: f32,
    /// Whether the physical mode resonator runs (`true` for modeled and hybrid, `false` for sampled).
    use_modeled: bool,
    /// Sample playback state for `"hybrid"` and `"sampled"` models.
    pub(crate) sample: SamplePlay,
}

impl Voice {
    pub fn free() -> Voice {
        Voice {
            note: Note { id: -1, port: -1, channel: -1, key: -1 },
            state: State::Free,
            held: false,
            sostenuto: false,
            order: 0,
            stamp: 0,
            swing: 0.0,
            note_tuning: 0.0,
            volume_target: 1.0,
            re: ZERO,
            im: ZERO,
            mode_hz: ZERO,
            mode_keep: ZERO,
            free: [ZERO; 2],
            turn: [ZERO; 2],
            gain: ZERO,
            free_half: [ZERO; 2],
            half: [ZERO; 2],
            groups: 0,
            pitch: 0.0,
            volume: 1.0,
            pan_l: 1.0,
            pan_r: 1.0,
            push: [0.0; 2],
            push_step: 0.0,
            push_left: 0,
            damper: 0.0,
            damp_rate: 0.0,
            reach: 0.0,
            offset: 0.0,
            last: 0.0,
            leak: 0.0,
            heard: 0.0,
            scale: 0.0,
            fade: 1.0,
            fade_step: 0.0,
            use_modeled: true,
            sample: SamplePlay::inactive(),
        }
    }

    /// A new note, still at rest: `strike` sets it moving.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        note: Note,
        stamp: u32,
        model: &Model,
        source: SourceKind,
        bank: Option<&SampleBank>,
        streams: Option<&mut Streams>,
        voicing: KeyVoicing,
        clavinet_pickup: ClavinetPickup,
        clavinet_mute: f32,
        s: Strike,
        pitch_semitones: f32,
        rate: f32,
    ) {
        let mut streams = streams;
        self.sample.stop(streams.as_deref_mut());
        *self = Voice { note, stamp, state: State::Sounding, held: true, use_modeled: source != SourceKind::Sampled, ..Voice::free() };
        self.damp_rate = 3.0 * LN_10 / (model.damper * rate);
        self.pitch = pitch_semitones;
        // Player-perspective stereo spread: gentle bass-left to treble-right (±21%), centered at Middle C (60)
        // so single Middle C notes stay identical on L/R and mono sum is always exact unity.
        let pan = ((f32::from(note.key) - 60.0) / 36.0).clamp(-1.0, 1.0) * 0.21;
        self.pan_l = 1.0 - pan;
        self.pan_r = 1.0 + pan;

        if self.use_modeled {
            // Deterministic per-key physical micro-variations + optional per-key voicing table offsets.
            let detune_cents = match model.kind {
                Kind::Tine => 0.65,
                Kind::Reed => 0.80,
                Kind::Clavinet => 0.50,
            } * key_var(note.key, 1)
                + voicing.tune_cents;
            let level_scale = if voicing.level_db == 0.0 { 1.0 } else { powf(10.0, voicing.level_db / 20.0) };
            let bell_voicing = if voicing.bell_db == 0.0 { 1.0 } else { powf(10.0, voicing.bell_db / 20.0) };
            let bark_voicing = if voicing.bark_db == 0.0 { 1.0 } else { powf(10.0, voicing.bark_db / 20.0) };
            let reach_var = (1.0 + 0.045 * key_var(note.key, 2)) * bark_voicing;
            let bell_var = (1.0 + 0.04 * key_var(note.key, 3)) * bell_voicing;

            let hz = frequency(note.key) * powf(2.0, detune_cents / 1200.0);
            let key_f = f32::from(note.key);
            // The decay time falls evenly in octaves from the lowest key to the highest, with register refinement.
            let place = ((key_f - 21.0) / 87.0).clamp(0.0, 1.0);
            let mut decay = model.decay[0] * powf(model.decay[1] / model.decay[0], place) * s.decay;
            if model.kind == Kind::Tine && key_f > 79.0 {
                // High treble tines (A5-C7) have crisp, fast crystalline decay.
                let hi = ((key_f - 79.0) / 17.0).clamp(0.0, 1.0);
                decay *= 1.0 - 0.24 * hi;
            }
            let mute = clavinet_mute.clamp(0.0, 1.0);
            if mute > 0.0 {
                // Yarn mute bar engagement shortens string sustain progressively into a staccato funk pluck.
                decay /= 1.0 + 11.0 * mute * mute;
            }
            for (i, m) in model.modes.iter().enumerate() {
                let mhz = hz * m.ratio;
                let mut mode_level = m.level;
                if model.kind == Kind::Clavinet && clavinet_pickup != ClavinetPickup::Cb && m.ratio > 1.5 {
                    let n = libm::roundf(m.ratio).max(1.0);
                    let cb = clavinet_comb(ClavinetPickup::Cb, n);
                    let target = clavinet_comb(clavinet_pickup, n);
                    if fabsf(cb) > 1e-3 {
                        mode_level *= target / cb;
                    } else if mode_level == 0.0 {
                        mode_level = target / n;
                    }
                }
                if mode_level == 0.0 || mhz > 0.45 * rate {
                    continue;
                }
                let (g, l) = (i / LANES, i % LANES);
                self.groups = g + 1;
                self.mode_hz[g][l] = mhz;
                let mut mode_decay = decay * m.decay;
                if mute > 0.0 && m.ratio > 1.5 {
                    mode_decay /= 1.0 + 1.5 * mute * (m.ratio - 1.0).min(8.0);
                }
                self.mode_keep[g][l] = expf(-3.0 * LN_10 / (mode_decay.max(0.002) * rate));
                let reg_mode = register_mode_gain(model.kind, key_f, m.ratio);
                self.gain[g][l] = if m.ratio > 1.5 { mode_level * s.bell * bell_var * reg_mode } else { mode_level * reg_mode };
            }
            self.update_modes(pitch_semitones, rate);
            // Low notes swing wider, so they bark sooner while treble stays crystalline.
            let (slope, lo, hi) = match model.kind {
                Kind::Tine => (0.62, 0.30, 2.15),
                Kind::Reed => (0.56, 0.34, 2.05),
                Kind::Clavinet => (0.30, 0.40, 1.80),
            };
            let reg_reach = register_reach_scale(model.kind, key_f);
            self.reach = model.reach * powf(261.63 / hz, slope).clamp(lo, hi) * reg_reach * reach_var;
            self.offset = model.offset;
            if model.corner > 0.0 {
                self.leak = expf(-PI * model.corner / rate);
                self.scale = 1.0;
            } else {
                // The change of flux grows with frequency; the coil and preamp of a real one level it, as this does.
                self.scale = rate / (PI * hz);
            }
            self.scale *= model.level * level_scale;
        }
        if source != SourceKind::Modeled {
            if let Some(bank) = bank {
                self.sample.trigger(note.key, s.velocity, s.decay, voicing, bank, streams, rate);
                self.swing = self.swing.max(self.sample.level());
            }
        }
    }

    /// The hammer hits, whether the part rests or moves.
    #[allow(clippy::too_many_arguments)]
    pub fn strike(
        &mut self,
        model: &Model,
        source: SourceKind,
        bank: Option<&SampleBank>,
        streams: Option<&mut Streams>,
        voicing: KeyVoicing,
        s: Strike,
        rate: f32,
    ) {
        if self.use_modeled && self.groups > 0 {
            let hz = frequency(self.note.key);
            let key_f = f32::from(self.note.key);
            // A harder hammer and a faster one touch for less time, which is what brings the upper modes out. Never longer
            // than 0.7 of a period, where the push would begin to cancel the note itself.
            let vel_exp = if model.kind == Kind::Tine { -0.62 } else { -0.38 };
            let soft = powf(4.0, 0.5 - s.hardness) * powf(s.velocity.max(0.01), vel_exp);
            let zone_contact = register_contact_scale(model.kind, key_f);
            let contact = (model.contact * 1e-3 * soft * zone_contact * powf(261.63 / hz, 0.75)).min(0.7 / hz);
            let n = ((contact * rate) as usize).max(2);
            let step = PI / n as f32;
            // The first mode's answer to a half sine of n samples and area 1, so the level does not follow the contact time.
            let x = PI * hz * n as f32 / rate;
            let near = 1.0 - (2.0 * x / PI) * (2.0 * x / PI);
            let raw_answer = if fabsf(near) < 1e-2 { PI / 4.0 } else { cosf(x) / near };
            let answer = if fabsf(raw_answer) < 0.1 { libm::copysignf(0.1, raw_answer) } else { raw_answer };
            let peak = s.velocity * step / 2.0 / answer;
            // The two samples before the first: the recurrence y = step * y1 - y2 then gives sin((i + 0.5) * step).
            self.push = [peak * sinf(-0.5 * step), peak * sinf(-1.5 * step)];
            self.push_step = 2.0 * cosf(step);
            self.push_left = n;
            self.swing = self.swing.max(s.velocity * self.reach);
        }
        if source != SourceKind::Modeled {
            if let Some(bank) = bank {
                self.sample.trigger(self.note.key, s.velocity, s.decay, voicing, bank, streams, rate);
                self.swing = self.swing.max(self.sample.level());
            }
        }
    }

    pub fn fade_out(&mut self, rate: f32) {
        if self.state == State::Sounding {
            self.state = State::Fading;
            self.fade_step = 1.0 / (FADE * rate);
        }
    }

    pub fn damper(&self) -> f32 {
        self.damper
    }

    pub fn pitch(&self) -> f32 {
        self.pitch
    }

    pub fn loudness(&self) -> f32 {
        self.swing * self.fade.max(0.0) * self.volume
    }

    /// Updates the mode rotation matrices for a pitch offset in semitones, preserving phase and damping.
    pub fn set_pitch(&mut self, semitones: f32, rate: f32) {
        if semitones == self.pitch {
            return;
        }
        self.update_modes(semitones, rate);
    }

    fn update_modes(&mut self, semitones: f32, rate: f32) {
        self.pitch = semitones;
        let ratio = if semitones == 0.0 { 1.0 } else { powf(2.0, semitones / 12.0) };
        let limit = 0.45 * rate;
        for g in 0..self.groups {
            for l in 0..LANES {
                let base_hz = self.mode_hz[g][l];
                if base_hz == 0.0 {
                    continue;
                }
                let hz = (base_hz * ratio).min(limit);
                let half = PI * hz / rate;
                let (sin, cos) = (sinf(half), cosf(half));
                let keep = self.mode_keep[g][l];
                self.free[0][g][l] = keep * (1.0 - 2.0 * sin * sin);
                self.free[1][g][l] = keep * 2.0 * sin * cos;
                let gain = self.gain[g][l];
                let half_keep = libm::sqrtf(keep);
                self.free_half[0][g][l] = gain * half_keep * cos;
                self.free_half[1][g][l] = gain * half_keep * sin;
            }
        }
        self.apply_damper();
    }

    /// Moves the damper: 0 is off the part, 1 fully on it.
    pub fn set_damper(&mut self, down: f32) {
        if down == self.damper {
            return;
        }
        self.damper = down;
        self.apply_damper();
    }

    fn apply_damper(&mut self) {
        if self.damper == 0.0 {
            self.turn = self.free;
            self.half = self.free_half;
            return;
        }
        let slow = expf(-self.damp_rate * self.damper);
        let half_slow = libm::sqrtf(slow);
        for g in 0..self.groups {
            for l in 0..LANES {
                // Felt takes the upper modes twice as fast.
                let (d, hd) = if g + l == 0 { (slow, half_slow) } else { (slow * slow, slow) };
                self.turn[0][g][l] = self.free[0][g][l] * d;
                self.turn[1][g][l] = self.free[1][g][l] * d;
                self.half[0][g][l] = self.free_half[0][g][l] * hd;
                self.half[1][g][l] = self.free_half[1][g][l] * hd;
            }
        }
    }

    /// The modeled part's sound at twice the rate into `x`, all but an electrostatic pickup's high-pass ([`Batch`]).
    fn sound(&mut self, x: &mut [f32], pickup: Pickup) {
        if self.use_modeled {
            let pushed = self.push_left.min(x.len() / 2);
            self.vibrate(x, pushed);
            self.push_left -= pushed;
            self.hear(x, pickup);
        }
    }

    /// Adds the samples, then the whole voice panned into `bus_l` / `bus_r`, two values a frame. True once ended.
    #[allow(clippy::too_many_arguments)]
    fn finish(
        &mut self,
        x: &mut [f32],
        bus_l: &mut [f32],
        bus_r: &mut [f32],
        bank: Option<&SampleBank>,
        streams: Option<&mut Streams>,
        window: &mut Window,
        rate: f32,
        stream_underruns: &mut u64,
    ) -> bool {
        if self.sample.active {
            if let Some(bank) = bank {
                let half_damper = if self.damper == 0.0 { 1.0 } else { expf(-0.5 * self.damp_rate * self.damper) };
                if self.sample.add_2x(x, bank, streams, window, self.pitch, half_damper) {
                    *stream_underruns += 1;
                    self.fade_out(rate);
                }
            } else {
                self.sample.stop(streams);
            }
        }
        let vol_from = self.volume;
        let vol_to = self.volume_target;
        let frames = (bus_l.len() / 2) as f32;
        if self.fade_step == 0.0 && vol_from == vol_to {
            // The ramp below with both steps 0, the same to the bit: the usual case, and one that vectorizes.
            let gain = self.fade.max(0.0) * vol_from;
            let (gl, gr) = (gain * self.pan_l, gain * self.pan_r);
            for ((out_l, out_r), &y) in bus_l.iter_mut().zip(bus_r.iter_mut()).zip(x.iter()) {
                *out_l += y * gl;
                *out_r += y * gr;
            }
        } else {
            let vol_step = if frames > 0.0 { (vol_to - vol_from) / frames } else { 0.0 };
            let (pl, pr) = (self.pan_l, self.pan_r);
            for (i, ((out_l, out_r), &y)) in bus_l.iter_mut().zip(bus_r.iter_mut()).zip(x.iter()).enumerate() {
                let t = 0.5 * i as f32;
                let gain = (self.fade - self.fade_step * t).max(0.0) * (vol_from + vol_step * t);
                let yg = y * gain;
                *out_l += yg * pl;
                *out_r += yg * pr;
            }
        }
        self.volume = vol_to;
        self.fade -= self.fade_step * frames;
        self.settle();
        let modeled_done = !self.use_modeled || (self.push_left == 0 && self.swing < SILENT);
        self.fade <= 0.0 || (modeled_done && !self.sample.active)
    }

    /// The displacement at each frame and half a frame later; the hammer pushes for the first `pushed` frames.
    fn vibrate(&mut self, x: &mut [f32], pushed: usize) {
        let frames = x.len() / 2;
        let mut push = [0.0f32; CHUNK];
        let [mut y1, mut y2] = self.push;
        for p in &mut push[..pushed] {
            *p = self.push_step * y1 - y2;
            y2 = y1;
            y1 = *p;
        }
        self.push = [y1, y2];
        // Each group's four modes over the whole run, then the next group's: a loop the compiler can vectorize. The
        // sums are made in the same order as a frame at a time, so the result is the same to the bit.
        let mut sum = [[[0.0f32; LANES]; 2]; CHUNK];
        let sum = &mut sum[..frames];
        for g in 0..self.groups {
            let k = Coefficients { c: self.turn[0][g], s: self.turn[1][g], gain: self.gain[g], hc: self.half[0][g], hs: self.half[1][g] };
            let (re, im) = (&mut self.re[g], &mut self.im[g]);
            let (first, rest) = sum.split_at_mut(pushed);
            k.run::<true>(re, im, first, &push[..pushed]);
            k.run::<false>(re, im, rest, &[]);
        }
        for (frame, [now, then]) in x.chunks_exact_mut(2).zip(sum.iter()) {
            frame[0] = now[0] + now[1] + (now[2] + now[3]);
            frame[1] = then[0] + then[1] + (then[2] + then[3]);
        }
    }

    /// The pickup, in place: a magnetic pickup hears the change of flux `1 / (1 + u^2)` at a distance `u` from its
    /// axis; an electrostatic pickup hears the inverse-gap capacitance `u / (1 - a)` above its corner frequency.
    fn hear(&mut self, x: &mut [f32], pickup: Pickup) {
        let (reach, offset) = (self.reach * pickup.reach, self.offset * pickup.offset);
        if self.leak > 0.0 {
            // Electrostatic comb-slot pickup: fringe-field capacitance of the reed passing through a polarized comb
            // slot, plus direct capacitive coupling to the chassis. Heard directly above `corner` (no differentiation),
            // giving warm, woody H2 + H3 + H5 bark without magnetic treble boost.
            let rest = 1.0 + offset * offset;
            let cap = |x: f32| {
                let d = reach * x;
                let u = d + offset;
                -d * (d + 2.0 * offset) / (rest * (1.0 + u * u)) - 0.12 * d
            };
            let scale = self.scale / (reach * 2.0 * offset / (rest * rest) + 0.12 * reach + 0.25);
            let mut heard = [0.0f32; 2 * CHUNK + 1];
            let heard = &mut heard[..=x.len()];
            heard[0] = cap(self.last);
            self.last = x[x.len() - 1];
            for (h, &v) in heard[1..].iter_mut().zip(x.iter()) {
                *h = cap(v);
            }
            for (v, h) in x.iter_mut().zip(heard.windows(2)) {
                *v = scale * (h[1] - h[0]);
            }
            // The high-pass, `heard = leak * heard + x`, follows in `Batch::flush`.
            return;
        }
        // The flux less its value at rest, in a form that keeps a small movement's precision.
        let rest = 1.0 + offset * offset;
        let flux = |x: f32| {
            let d = reach * x;
            -d * (d + 2.0 * offset) / (rest * (1.0 + (d + offset) * (d + offset)))
        };
        // Levels the pickup's sensitivity over its positions, not fully: a close pickup is still a little louder.
        let scale = self.scale / (reach * 2.0 * offset / (rest * rest) + 0.35 * reach + 0.1);
        // The last value again, with the pickup where it is now: a moving pickup makes no click.
        let mut heard = [0.0f32; 2 * CHUNK + 1];
        let heard = &mut heard[..=x.len()];
        heard[0] = flux(self.last);
        self.last = x[x.len() - 1];
        for (h, &v) in heard[1..].iter_mut().zip(x.iter()) {
            *h = flux(v);
        }
        for (v, h) in x.iter_mut().zip(heard.windows(2)) {
            *v = scale * (h[1] - h[0]);
        }
    }

    /// Clears what has decayed to nothing, before it becomes a denormal number, and measures the rest.
    fn settle(&mut self) {
        let mut swing = 0.0;
        for g in 0..self.groups {
            for l in 0..LANES {
                let size = fabsf(self.re[g][l]) + fabsf(self.im[g][l]);
                if size < 1e-15 {
                    self.re[g][l] = 0.0;
                    self.im[g][l] = 0.0;
                }
                swing += size * fabsf(self.gain[g][l]);
            }
        }
        if fabsf(self.heard) < 1e-15 {
            self.heard = 0.0;
        }
        self.swing = (swing * self.reach).max(self.sample.level());
    }
}

/// Up to four voices rendered side by side, so that their electrostatic pickups' high-passes, each a long chain of steps
/// that wait on the one before, overlap. Each voice's sound is the same to the bit, and the voices reach the bus in turn.
pub struct Batch {
    at: [usize; LANES],
    x: [[f32; 2 * CHUNK]; LANES],
    count: usize,
}

impl Batch {
    pub const EMPTY: Batch = Batch { at: [0; LANES], x: [[0.0; 2 * CHUNK]; LANES], count: 0 };

    /// Adds voice `i` to `bus_l`/`bus_r`, now or with the voices after it; `ended` is given each one that is over.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        voices: &mut [Voice],
        i: usize,
        bus_l: &mut [f32],
        bus_r: &mut [f32],
        pickup: Pickup,
        bank: Option<&SampleBank>,
        streams: Option<&mut Streams>,
        window: &mut Window,
        rate: f32,
        stream_underruns: &mut u64,
        ended: &mut impl FnMut(&mut Voice, Option<&mut Streams>),
    ) {
        let mut streams = streams;
        if !(voices[i].use_modeled && voices[i].leak > 0.0) {
            self.flush(voices, bus_l, bus_r, bank, streams.as_deref_mut(), window, rate, stream_underruns, ended);
            let mut x = [0.0f32; 2 * CHUNK];
            let x = &mut x[..bus_l.len()];
            let v = &mut voices[i];
            v.sound(x, pickup);
            if v.finish(x, bus_l, bus_r, bank, streams.as_deref_mut(), window, rate, stream_underruns) {
                ended(v, streams);
            }
            return;
        }
        // Modeled, so `sound` writes every value.
        voices[i].sound(&mut self.x[self.count][..bus_l.len()], pickup);
        self.at[self.count] = i;
        self.count += 1;
        if self.count == LANES {
            self.flush(voices, bus_l, bus_r, bank, streams, window, rate, stream_underruns, ended);
        }
    }

    /// Finishes the voices waiting. A lane with no voice runs with nothing to keep, and is not read.
    #[allow(clippy::too_many_arguments)]
    pub fn flush(
        &mut self,
        voices: &mut [Voice],
        bus_l: &mut [f32],
        bus_r: &mut [f32],
        bank: Option<&SampleBank>,
        streams: Option<&mut Streams>,
        window: &mut Window,
        rate: f32,
        stream_underruns: &mut u64,
        ended: &mut impl FnMut(&mut Voice, Option<&mut Streams>),
    ) {
        if self.count == 0 {
            return;
        }
        let mut streams = streams;
        let n = bus_l.len();
        let (mut heard, mut leak) = ([0.0f32; LANES], [0.0f32; LANES]);
        for k in 0..self.count {
            (heard[k], leak[k]) = (voices[self.at[k]].heard, voices[self.at[k]].leak);
        }
        for t in 0..n {
            for k in 0..LANES {
                heard[k] = leak[k] * heard[k] + self.x[k][t];
                self.x[k][t] = heard[k];
            }
        }
        for k in 0..self.count {
            let v = &mut voices[self.at[k]];
            v.heard = heard[k];
            if v.finish(&mut self.x[k][..n], bus_l, bus_r, bank, streams.as_deref_mut(), window, rate, stream_underruns) {
                ended(v, streams.as_deref_mut());
            }
        }
        self.count = 0;
    }
}

/// One group's rotation and outputs, for [`Voice::vibrate`].
struct Coefficients {
    c: [f32; LANES],
    s: [f32; LANES],
    gain: [f32; LANES],
    hc: [f32; LANES],
    hs: [f32; LANES],
}

impl Coefficients {
    /// Adds the group's displacement now and half a frame later to `sum`, a frame at a time.
    #[inline(always)]
    fn run<const PUSHED: bool>(&self, re: &mut [f32; LANES], im: &mut [f32; LANES], sum: &mut [[[f32; LANES]; 2]], push: &[f32]) {
        let Coefficients { c, s, gain, hc, hs } = *self;
        let (mut r0, mut i0) = (*re, *im);
        for (f, [now, then]) in sum.iter_mut().enumerate() {
            let (mut r1, mut i1) = ([0.0f32; LANES], [0.0f32; LANES]);
            for l in 0..LANES {
                let r = if PUSHED { r0[l] + push[f] } else { r0[l] };
                let i = i0[l];
                now[l] += gain[l] * i;
                then[l] += hc[l] * i + hs[l] * r;
                r1[l] = r * c[l] - i * s[l];
                i1[l] = r * s[l] + i * c[l];
            }
            (r0, i0) = (r1, i1);
        }
        (*re, *im) = (r0, i0);
    }
}

/// Deterministic per-key micro-variation in [-1.0, 1.0], with zero RNG state or drift.
fn key_var(key: i16, salt: u32) -> f32 {
    let mut h = (key as u32).wrapping_mul(0x9e37_79b9) ^ salt.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 16;
    h = h.wrapping_mul(0x7feb_352d);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846c_a68b);
    h ^= h >> 16;
    (h as i32 as f32) * (1.0 / 2_147_483_648.0)
}

/// Register-dependent hammer contact-time scaling: models graduated neoprene hardness zones across a tine keyboard
/// (softer bass tips -> harder treble tips) and reed/tangent register response.
fn register_contact_scale(kind: Kind, key_f: f32) -> f32 {
    match kind {
        // 5 graduated neoprene durometer zones across C2 (36) to C7 (96): longer warm contact in bass, crisp in treble.
        Kind::Tine => {
            let reg = ((key_f - 36.0) / 60.0).clamp(0.0, 1.0);
            1.14 - 0.34 * reg
        }
        // Tapered reed hammer graduation: slightly fuller low-mid strike, nimble upper register.
        Kind::Reed => {
            let reg = ((key_f - 36.0) / 54.0).clamp(0.0, 1.0);
            1.08 - 0.18 * reg
        }
        Kind::Clavinet => 1.0,
    }
}

/// Register-dependent pickup reach scaling for authentic low-mid bark and clean crystalline treble.
fn register_reach_scale(kind: Kind, key_f: f32) -> f32 {
    match kind {
        Kind::Tine => {
            // Bass/low-mid (C2-E4): richer magnetic bark on hard strikes; high treble (A5-C7): pure crystalline chime.
            if key_f < 64.0 {
                let lo = ((64.0 - key_f) / 28.0).clamp(0.0, 1.0);
                1.0 + 0.12 * lo
            } else if key_f > 79.0 {
                let hi = ((key_f - 79.0) / 17.0).clamp(0.0, 1.0);
                1.0 - 0.18 * hi
            } else {
                1.0
            }
        }
        Kind::Reed => {
            // Low-mids dig into aggressive electrostatic H2/H3/H4 bark; upper register sings sweetly.
            if key_f < 64.0 {
                let lo = ((64.0 - key_f) / 24.0).clamp(0.0, 1.0);
                1.0 + 0.10 * lo
            } else if key_f > 72.0 {
                let hi = ((key_f - 72.0) / 24.0).clamp(0.0, 1.0);
                1.0 - 0.22 * hi
            } else {
                1.0
            }
        }
        Kind::Clavinet => 1.0,
    }
}

/// Register-dependent overtone voicing: brings out the singing mid-register bell and tames harsh metallic treble ring.
fn register_mode_gain(kind: Kind, key_f: f32, ratio: f32) -> f32 {
    if ratio <= 1.5 {
        return 1.0;
    }
    match kind {
        Kind::Tine => {
            if key_f < 60.0 {
                // Bass/low-mid: warm fundamental, gently tamed extreme inharmonics.
                if ratio > 10.0 {
                    0.72
                } else {
                    0.92
                }
            } else if key_f <= 79.0 {
                // Mid/upper-mid (C4-G5): classic singing bell chime.
                let bell_peak = 1.0 - fabsf((key_f - 71.0) / 10.0).min(1.0);
                if ratio < 10.0 {
                    1.0 + 0.18 * bell_peak
                } else {
                    0.85
                }
            } else {
                // High treble (G#5-C7): crystalline bell with zero harsh metallic ring.
                let hi = ((key_f - 79.0) / 17.0).clamp(0.0, 1.0);
                if ratio > 10.0 {
                    1.0 - 0.75 * hi
                } else {
                    1.0 - 0.28 * hi
                }
            }
        }
        Kind::Reed => {
            if key_f > 67.0 {
                let hi = ((key_f - 67.0) / 24.0).clamp(0.0, 1.0);
                if ratio > 10.0 {
                    1.0 - 0.65 * hi
                } else {
                    1.0 - 0.25 * hi
                }
            } else {
                1.0
            }
        }
        Kind::Clavinet => {
            if key_f > 72.0 && ratio > 8.0 {
                let hi = ((key_f - 72.0) / 24.0).clamp(0.0, 1.0);
                1.0 - 0.45 * hi
            } else {
                1.0
            }
        }
    }
}

/// Equal temperament at A = 440 Hz.
fn frequency(key: i16) -> f32 {
    440.0 * powf(2.0, (f32::from(key) - 69.0) / 12.0)
}
