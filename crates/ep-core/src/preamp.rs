// SPDX-License-Identifier: AGPL-3.0-or-later
//! What every note shares: the drive at twice the sample rate, the way down to one, the tone controls and the tremolo;
//! and the noise of the mechanics.

use crate::model::{Kind, Thump};
use crate::{Settings, CHUNK};
use core::f32::consts::{LN_10, PI, TAU};
use libm::{cosf, expf, fabsf, hypotf, powf, sinf};

/// The half-band filter's taps each side of its middle.
const SIDE: usize = 11;
const HISTORY: usize = 2 * SIDE;
/// Under this (-140 dB) the filters are emptied.
const SILENT: f32 = 1e-7;

pub struct Preamp {
    rate: f32,
    taps: [f32; SIDE],
    history: [f32; HISTORY],
    /// Drive, bass, treble, level, tremolo depth and width, on their way to the settings.
    now: [f32; 6],
    /// The gain of each side at the last run's end, and the tremolo's place in its turn (0 to 1).
    sides: [f32; 2],
    turn: f32,
    low: f32,
    high: f32,
    dc: f32,
    /// Per-type preamp/speaker voicing filter states.
    v_hp: f32,
    v_lp: f32,
    v_mid_lo: f32,
    v_mid_hi: f32,
    /// The filters are empty.
    pub rested: bool,
}

/// The preamp's curve: a rational tanh that rests off its middle, so even harmonics come first, then odd.
fn warm(x: f32) -> f32 {
    const BIAS: f32 = 0.25;
    const REST: f32 = BIAS * (27.0 + BIAS * BIAS) / (27.0 + 9.0 * BIAS * BIAS);
    let z = (x + BIAS).clamp(-3.0, 3.0);
    z * (27.0 + z * z) / (27.0 + 9.0 * z * z) - REST
}

/// The part of the way a one-pole low-pass goes each sample.
fn follow(hz: f32, rate: f32) -> f32 {
    1.0 - expf(-TAU * hz / rate)
}

fn gain(db: f32) -> f32 {
    powf(10.0, db / 20.0)
}

impl Preamp {
    pub fn new(rate: f32) -> Preamp {
        // A half-band low-pass: the ideal one's taps under a Blackman window, scaled to pass 0 Hz at 1 with a middle
        // tap of a half. Every second tap is 0.
        let mut taps = [0.0; SIDE];
        for (i, t) in taps.iter_mut().enumerate().step_by(2) {
            let k = (i + 1) as f32;
            let at = PI * k / (SIDE + 1) as f32;
            *t = sinf(PI * k / 2.0) / (PI * k) * (0.42 + 0.5 * cosf(at) + 0.08 * cosf(2.0 * at));
        }
        let sum: f32 = taps.iter().sum();
        let taps = taps.map(|t| t * 0.25 / sum);
        Preamp {
            rate,
            taps,
            history: [0.0; HISTORY],
            now: [0.0; 6],
            sides: [0.0; 2],
            turn: 0.0,
            low: 0.0,
            high: 0.0,
            dc: 0.0,
            v_hp: 0.0,
            v_lp: 0.0,
            v_mid_lo: 0.0,
            v_mid_hi: 0.0,
            rested: true,
        }
    }

    /// Plays one run of at most `CHUNK` frames: `bus` is the voices' sum at twice the rate, `noise` the mechanics' at
    /// the rate itself.
    pub fn run(&mut self, bus: &mut [f32], noise: &[f32], kind: Kind, s: &Settings, left: &mut [f32], right: &mut [f32]) {
        let n = left.len();
        let width = if s.tremolo_stereo { -1.0 } else { 1.0 };
        let to = [s.drive, gain(s.bass) - 1.0, gain(s.treble) - 1.0, gain(s.level), s.tremolo_depth, width];
        // A setting nears its new value with a time constant of 10 ms, in straight lines a run long.
        let near = if self.rested { 1.0 } else { (n as f32 / (0.01 * self.rate)).min(1.0) };
        let mut from = self.now;
        for (now, to) in self.now.iter_mut().zip(to) {
            *now += (to - *now) * near;
        }
        self.turn += s.tremolo_rate * n as f32 / self.rate;
        self.turn -= self.turn as u32 as f32;
        let sway = sinf(TAU * self.turn);
        let [_, _, _, level, depth, width] = self.now;
        let mut sides = self.sides;
        self.sides = [sway, sway * width].map(|sway| level * (1.0 - depth * (0.5 - 0.5 * sway)));
        if self.rested {
            (from, sides) = (self.now, self.sides);
            self.rested = false;
        }

        let step = 1.0 / n as f32;
        self.drive(bus, from[0], (self.now[0] - from[0]) * step * 0.5);
        let mut mono = [0.0f32; CHUNK];
        self.halve(bus, &mut mono[..n]);

        let (low, high, dc) = (follow(180.0, self.rate), follow(2200.0, self.rate), follow(8.0, self.rate));
        let (tine_lp, tine_body) = (follow(4200.0, self.rate), follow(320.0, self.rate));
        let (reed_hp, reed_lp, reed_mlo, reed_mhi) = (follow(100.0, self.rate), follow(3500.0, self.rate), follow(550.0, self.rate), follow(1300.0, self.rate));
        let mut peak = 0.0f32;
        for i in 0..n {
            let at = (i + 1) as f32 * step;
            let mix = |a: f32, b: f32| a + (b - a) * at;
            let x = mono[i] + noise[i];
            peak = peak.max(fabsf(x));
            self.dc += dc * (x - self.dc);
            let x = x - self.dc;
            let x = match kind {
                Kind::Tine => {
                    self.v_lp += tine_lp * (x - self.v_lp);
                    self.v_mid_lo += tine_body * (self.v_lp - self.v_mid_lo);
                    self.v_lp + 0.22 * self.v_mid_lo
                }
                Kind::Reed => {
                    self.v_hp += reed_hp * (x - self.v_hp);
                    let hp = x - self.v_hp;
                    self.v_lp += reed_lp * (hp - self.v_lp);
                    self.v_mid_lo += reed_mlo * (self.v_lp - self.v_mid_lo);
                    self.v_mid_hi += reed_mhi * (self.v_lp - self.v_mid_hi);
                    self.v_lp + 0.85 * (self.v_mid_hi - self.v_mid_lo)
                }
                Kind::Clavinet => x,
            };
            self.low += low * (x - self.low);
            self.high += high * (x - self.high);
            let y = x + mix(from[1], self.now[1]) * self.low + mix(from[2], self.now[2]) * (x - self.high);
            left[i] = y * mix(sides[0], self.sides[0]);
            right[i] = y * mix(sides[1], self.sides[1]);
        }
        let left_over = fabsf(self.low)
            + fabsf(self.high)
            + fabsf(self.dc)
            + fabsf(self.v_hp)
            + fabsf(self.v_lp)
            + fabsf(self.v_mid_lo)
            + fabsf(self.v_mid_hi)
            + self.history.iter().fold(0.0, |m, x| m + fabsf(*x));
        if peak + left_over < SILENT {
            *self = Preamp { taps: self.taps, turn: self.turn, ..Preamp::new(self.rate) };
        }
    }

    /// Drive 0 leaves the signal alone.
    fn drive(&mut self, bus: &mut [f32], from: f32, step: f32) {
        if from == 0.0 && step == 0.0 {
            return;
        }
        for (i, x) in bus.iter_mut().enumerate() {
            let d = from + step * i as f32;
            let push = 1.0 + 16.0 * d * d;
            // Louder than the push takes back, but not by much: the knob is for the color.
            let wet = warm(push * *x) * (1.0 + d) / push;
            *x += (4.0 * d).min(1.0) * (wet - *x);
        }
    }

    /// From twice the rate to the rate.
    fn halve(&mut self, bus: &[f32], out: &mut [f32]) {
        let mut line = [0.0f32; HISTORY + 2 * CHUNK];
        let line = &mut line[..HISTORY + bus.len()];
        line[..HISTORY].copy_from_slice(&self.history);
        line[HISTORY..].copy_from_slice(bus);
        for (i, y) in out.iter_mut().enumerate() {
            let middle = 2 * i + SIDE + 1;
            *y = 0.5 * line[middle];
            for k in (0..SIDE).step_by(2) {
                *y += self.taps[k] * (line[middle - k - 1] + line[middle + k + 1]);
            }
        }
        self.history.copy_from_slice(&line[bus.len()..]);
    }
}

/// The sound of dampers landing: a knock of the action and a brush of felt. One for all notes, since they add up.
pub struct Mechanics {
    rate: f32,
    re: f32,
    im: f32,
    brush: f32,
    /// The brush's level, eased in, and its noise after the low-pass.
    eased: f32,
    felt: f32,
    seed: u32,
}

impl Mechanics {
    pub fn new(rate: f32) -> Mechanics {
        Mechanics { rate, re: 0.0, im: 0.0, brush: 0.0, eased: 0.0, felt: 0.0, seed: 0x9e37_79b9 }
    }

    pub fn land(&mut self, level: f32) {
        self.re = if self.re < 0.0 { -hypotf(self.re, level) } else { hypotf(self.re, level) };
        self.brush = hypotf(self.brush, level);
    }

    pub fn quiet(&self) -> bool {
        self.brush == 0.0
    }

    pub fn run(&mut self, t: &Thump, out: &mut [f32]) {
        if self.quiet() {
            out.fill(0.0);
            return;
        }
        let keep = expf(-3.0 * LN_10 / (t.decay * self.rate));
        let turn = TAU * t.hz / self.rate;
        let (c, s) = (keep * cosf(turn), keep * sinf(turn));
        let (ease, cut) = (follow(400.0, self.rate), follow(t.noise_hz, self.rate));
        for y in out.iter_mut() {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 17;
            self.seed ^= self.seed << 5;
            let white = self.seed as i32 as f32 * (1.0 / 2_147_483_648.0);
            self.eased += ease * (self.brush - self.eased);
            self.brush *= keep;
            self.felt += cut * (white * self.eased - self.felt);
            (self.re, self.im) = (self.re * c - self.im * s, self.re * s + self.im * c);
            *y = self.im + self.felt;
        }
        if self.brush + self.eased + fabsf(self.re) + fabsf(self.im) + fabsf(self.felt) < SILENT {
            *self = Mechanics { seed: self.seed, ..Mechanics::new(self.rate) };
        }
    }
}
