// SPDX-License-Identifier: AGPL-3.0-or-later
//! What every note shares: the drive at twice the sample rate, the way down to one, the tone controls, cabinet
//! voicing and optical tremolo; and the noise of the mechanics (both key-on impacts and key-off dampers).

use crate::model::{Attack, Cabinet, ClavinetRocker, Kind, Thump, TremoloShape};
use crate::{Settings, CHUNK};
use core::f32::consts::{LN_10, PI, TAU};
use libm::{cosf, expf, fabsf, hypotf, powf, sinf};

/// Active preamp voicing configuration for a render chunk.
#[derive(Clone, Copy)]
pub struct PreampVoicing {
    pub kind: Kind,
    pub cabinet: Cabinet,
    pub tremolo_shape: TremoloShape,
    pub tremolo_stereo: bool,
    pub rocker: ClavinetRocker,
}

/// The half-band filter's taps each side of its middle.
const SIDE: usize = 11;
const HISTORY: usize = 2 * SIDE;
/// Under this (-140 dB) the filters are emptied.
const SILENT: f32 = 1e-7;
/// The output's ceiling, -1 dBFS: the limiter holds the peaks here, and the soft knee above it never reaches 1.
const CEILING: f32 = 0.891;

pub struct Preamp {
    rate: f32,
    taps: [f32; SIDE],
    history: [[f32; HISTORY]; 2],
    /// Drive, bass, treble, level, tremolo depth and width, on their way to the settings.
    now: [f32; 6],
    /// The gain of each side at the last run's end, and the tremolo's place in its turn (0 to 1).
    sides: [f32; 2],
    turn: f32,
    low: [f32; 2],
    high: [f32; 2],
    dc: [f32; 2],
    /// Per-type preamp/speaker cabinet voicing filter states (stereo).
    v_hp: [f32; 2],
    v_lp: [f32; 2],
    v_body: [f32; 2],
    v_mid_lo: [f32; 2],
    v_mid_hi: [f32; 2],
    v_pres_lo: [f32; 2],
    v_pres_hi: [f32; 2],
    /// Clavinet D6 4-band passive rocker EQ filter states (stereo).
    r_soft: [f32; 2],
    r_mid_lo: [f32; 2],
    r_mid_hi: [f32; 2],
    r_treb_lo: [f32; 2],
    r_treb_hi: [f32; 2],
    r_bril_lp: [f32; 2],
    /// The limiter: the peak it holds (never under the ceiling), the samples left to hold it, and the gain it applies.
    peak: f32,
    hold: u32,
    duck: f32,
    /// The filters are empty.
    pub rested: bool,
}

/// Asymmetric rational tanh: even harmonics emerge first, then odd. `bias` sets the tube/transistor asymmetry.
fn warm_biased(x: f32, bias: f32) -> f32 {
    let rest = bias * (27.0 + bias * bias) / (27.0 + 9.0 * bias * bias);
    let z = (x + bias).clamp(-3.0, 3.0);
    z * (27.0 + z * z) / (27.0 + 9.0 * z * z) - rest
}

/// What gets past the limiter before it has caught up, bent smoothly from the ceiling toward 1, which it never reaches.
fn bound(x: f32) -> f32 {
    let size = fabsf(x);
    if size <= CEILING {
        return x;
    }
    let (room, z) = (1.0 - CEILING, (size - CEILING) / (1.0 - CEILING));
    libm::copysignf(CEILING + room * z / (1.0 + z), x)
}

/// The part of the way a one-pole low-pass goes each sample.
fn follow(hz: f32, rate: f32) -> f32 {
    1.0 - expf(-TAU * hz / rate)
}

fn gain(db: f32) -> f32 {
    powf(10.0, db / 20.0)
}

/// Tremolo modulation per selected waveform, returning [left_gain, right_gain].
fn tremolo_sides(shape: TremoloShape, turn: f32, level: f32, depth: f32, stereo: bool) -> [f32; 2] {
    let eval = |phase: f32| -> f32 {
        let p = phase - (phase as u32 as f32);
        match shape {
            TremoloShape::OpticalSuitcase => {
                // Suitcase incandescent-bulb + photocell optical autopan: rounded peaks and warm crossover.
                let u = (0.5 + 0.5 * sinf(TAU * p)).clamp(0.0, 1.0);
                let smooth = u * u * (3.0 - 2.0 * u);
                0.35 * u + 0.65 * smooth
            }
            TremoloShape::OpticalReed => {
                // Wurlitzer 200A neon/LDR optical tremolo: asymmetric triangular wave with warm swell.
                let tri = if p < 0.42 { p / 0.42 } else { (1.0 - p) / 0.58 };
                tri * (0.65 + 0.35 * tri)
            }
            TremoloShape::Sine => 0.5 + 0.5 * sinf(TAU * p),
            TremoloShape::Triangle => {
                if p < 0.5 {
                    2.0 * p
                } else {
                    2.0 * (1.0 - p)
                }
            }
            TremoloShape::Square => {
                // Soft-edged chopper square: steep transitions without hard-step clicks.
                0.5 + 0.5 * warm_biased(6.0 * sinf(TAU * p), 0.0)
            }
        }
    };
    let l_mod = eval(turn);
    let r_mod = if stereo { eval(turn + 0.5) } else { l_mod };
    [level * (1.0 - depth * (1.0 - l_mod)), level * (1.0 - depth * (1.0 - r_mod))]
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
            history: [[0.0; HISTORY]; 2],
            now: [0.0; 6],
            sides: [0.0; 2],
            turn: 0.0,
            low: [0.0; 2],
            high: [0.0; 2],
            dc: [0.0; 2],
            v_hp: [0.0; 2],
            v_lp: [0.0; 2],
            v_body: [0.0; 2],
            v_mid_lo: [0.0; 2],
            v_mid_hi: [0.0; 2],
            v_pres_lo: [0.0; 2],
            v_pres_hi: [0.0; 2],
            r_soft: [0.0; 2],
            r_mid_lo: [0.0; 2],
            r_mid_hi: [0.0; 2],
            r_treb_lo: [0.0; 2],
            r_treb_hi: [0.0; 2],
            r_bril_lp: [0.0; 2],
            peak: CEILING,
            hold: 0,
            duck: 1.0,
            rested: true,
        }
    }

    /// Plays one run of at most `CHUNK` frames: `bus_l`/`bus_r` are the voices' stereo sum at twice the rate,
    /// `noise` is the mechanics' signal at the rate itself.
    #[allow(clippy::too_many_arguments)]
    pub fn run(&mut self, bus_l: &mut [f32], bus_r: &mut [f32], noise: &[f32], voicing: PreampVoicing, s: &Settings, left: &mut [f32], right: &mut [f32]) {
        let n = left.len();
        let width = if voicing.tremolo_stereo { -1.0 } else { 1.0 };
        let to = [s.drive, gain(s.bass) - 1.0, gain(s.treble) - 1.0, gain(s.level), s.tremolo_depth, width];
        // A setting nears its new value with a time constant of 10 ms, in straight lines a run long.
        let near = if self.rested { 1.0 } else { (n as f32 / (0.01 * self.rate)).min(1.0) };
        let mut from = self.now;
        for (now, to) in self.now.iter_mut().zip(to) {
            *now += (to - *now) * near;
        }
        self.turn += s.tremolo_rate * n as f32 / self.rate;
        self.turn -= self.turn as u32 as f32;
        let [_, _, _, level, depth, _] = self.now;
        let mut sides = self.sides;
        self.sides = tremolo_sides(voicing.tremolo_shape, self.turn, level, depth, voicing.tremolo_stereo);
        if self.rested {
            (from, sides) = (self.now, self.sides);
            self.rested = false;
        }

        let step = 1.0 / n as f32;
        let d_step = (self.now[0] - from[0]) * step * 0.5;
        self.drive(bus_l, voicing.kind, from[0], d_step);
        self.drive(bus_r, voicing.kind, from[0], d_step);
        let mut ch = [[0.0f32; CHUNK]; 2];
        self.halve(0, bus_l, &mut ch[0][..n]);
        self.halve(1, bus_r, &mut ch[1][..n]);

        let (low, high, dc) = (follow(180.0, self.rate), follow(2200.0, self.rate), follow(8.0, self.rate));
        // Suitcase 4x10 cabinet voicing: 38 Hz tight sub-HPF, 125 Hz warm cabinet punch, 450 Hz scoop,
        // 2.4 kHz bell presence, smooth 5.2 kHz speaker rolloff.
        let (tine_hp, tine_lp, tine_body) = (follow(38.0, self.rate), follow(5200.0, self.rate), follow(125.0, self.rate));
        let (tine_mlo, tine_mhi) = (follow(280.0, self.rate), follow(750.0, self.rate));
        let (tine_plo, tine_phi) = (follow(1500.0, self.rate), follow(3800.0, self.rate));
        // Twin 2x12 open-back voicing: 55 Hz HPF, deeper 500 Hz scoop, sparkling 3.2 kHz chime, 7.2 kHz rolloff.
        let (twin_hp, twin_lp) = (follow(55.0, self.rate), follow(7200.0, self.rate));
        let (twin_plo, twin_phi) = (follow(2000.0, self.rate), follow(4800.0, self.rate));
        // Wurlitzer 200A dual-speaker voicing: 100 Hz HPF, resonant 800-1300 Hz midrange bite, 3.8 kHz rolloff.
        let (reed_hp, reed_lp, reed_mlo, reed_mhi) = (follow(100.0, self.rate), follow(3800.0, self.rate), follow(580.0, self.rate), follow(1450.0, self.rate));
        // Clavinet D6 preamp voicing: 80 Hz HPF, 1.2-3.5 kHz funk presence, crisp 9.5 kHz air smoothing.
        let (clav_hp, clav_lp, clav_plo, clav_phi) = (follow(80.0, self.rate), follow(9500.0, self.rate), follow(1100.0, self.rate), follow(3600.0, self.rate));
        // Clavinet D6 4-band passive rocker EQ corner frequencies.
        let (rk_soft, rk_mlo, rk_mhi) = (follow(1200.0, self.rate), follow(500.0, self.rate), follow(1400.0, self.rate));
        let (rk_tlo, rk_thi, rk_bril) = (follow(1800.0, self.rate), follow(4500.0, self.rate), follow(4000.0, self.rate));
        let rocker_active = voicing.rocker.any();

        // The limiter catches a peak in a tenth of a millisecond, holds it 40 ms, longer than a period of the lowest key (A0), and
        // lets go with a time constant of 300 ms, so a held chord is turned down rather than bent.
        let (attack, hold, release) = (follow(1600.0, self.rate), (0.04 * self.rate) as u32, expf(-1.0 / (0.3 * self.rate)));
        let mut peak = 0.0f32;
        for i in 0..n {
            let at = (i + 1) as f32 * step;
            let mix = |a: f32, b: f32| a + (b - a) * at;
            let bass_amt = mix(from[1], self.now[1]);
            let treble_amt = mix(from[2], self.now[2]);
            let mut out = [0.0f32; 2];
            for c in 0..2 {
                let x = ch[c][i] + noise[i];
                peak = peak.max(fabsf(x));
                self.dc[c] += dc * (x - self.dc[c]);
                let x = x - self.dc[c];
                let mut x = match voicing.cabinet {
                    Cabinet::Suitcase4x10 => {
                        self.v_hp[c] += tine_hp * (x - self.v_hp[c]);
                        let hp = x - self.v_hp[c];
                        self.v_lp[c] += tine_lp * (hp - self.v_lp[c]);
                        let base = self.v_lp[c];
                        self.v_body[c] += tine_body * (base - self.v_body[c]);
                        self.v_mid_lo[c] += tine_mlo * (base - self.v_mid_lo[c]);
                        self.v_mid_hi[c] += tine_mhi * (base - self.v_mid_hi[c]);
                        self.v_pres_lo[c] += tine_plo * (base - self.v_pres_lo[c]);
                        self.v_pres_hi[c] += tine_phi * (base - self.v_pres_hi[c]);
                        let mid_scoop = self.v_mid_hi[c] - self.v_mid_lo[c];
                        let presence = self.v_pres_hi[c] - self.v_pres_lo[c];
                        base + 0.24 * self.v_body[c] - 0.16 * mid_scoop + 0.14 * presence
                    }
                    Cabinet::Twin => {
                        self.v_hp[c] += twin_hp * (x - self.v_hp[c]);
                        let hp = x - self.v_hp[c];
                        self.v_lp[c] += twin_lp * (hp - self.v_lp[c]);
                        let base = self.v_lp[c];
                        self.v_mid_lo[c] += tine_mlo * (base - self.v_mid_lo[c]);
                        self.v_mid_hi[c] += tine_mhi * (base - self.v_mid_hi[c]);
                        self.v_pres_lo[c] += twin_plo * (base - self.v_pres_lo[c]);
                        self.v_pres_hi[c] += twin_phi * (base - self.v_pres_hi[c]);
                        let mid_scoop = self.v_mid_hi[c] - self.v_mid_lo[c];
                        let chime = self.v_pres_hi[c] - self.v_pres_lo[c];
                        base - 0.28 * mid_scoop + 0.24 * chime
                    }
                    Cabinet::Wurli200a => {
                        self.v_hp[c] += reed_hp * (x - self.v_hp[c]);
                        let hp = x - self.v_hp[c];
                        self.v_lp[c] += reed_lp * (hp - self.v_lp[c]);
                        self.v_mid_lo[c] += reed_mlo * (self.v_lp[c] - self.v_mid_lo[c]);
                        self.v_mid_hi[c] += reed_mhi * (self.v_lp[c] - self.v_mid_hi[c]);
                        self.v_lp[c] + 0.62 * (self.v_mid_hi[c] - self.v_mid_lo[c])
                    }
                    Cabinet::ClavinetD6 => {
                        self.v_hp[c] += clav_hp * (x - self.v_hp[c]);
                        let hp = x - self.v_hp[c];
                        self.v_lp[c] += clav_lp * (hp - self.v_lp[c]);
                        let base = self.v_lp[c];
                        self.v_pres_lo[c] += clav_plo * (base - self.v_pres_lo[c]);
                        self.v_pres_hi[c] += clav_phi * (base - self.v_pres_hi[c]);
                        base + 0.32 * (self.v_pres_hi[c] - self.v_pres_lo[c])
                    }
                    Cabinet::Direct => x,
                };
                if rocker_active {
                    self.r_soft[c] += rk_soft * (x - self.r_soft[c]);
                    self.r_mid_lo[c] += rk_mlo * (x - self.r_mid_lo[c]);
                    self.r_mid_hi[c] += rk_mhi * (x - self.r_mid_hi[c]);
                    self.r_treb_lo[c] += rk_tlo * (x - self.r_treb_lo[c]);
                    self.r_treb_hi[c] += rk_thi * (x - self.r_treb_hi[c]);
                    self.r_bril_lp[c] += rk_bril * (x - self.r_bril_lp[c]);
                    let mut shaped = x;
                    if voicing.rocker.soft {
                        shaped -= 0.38 * (x - self.r_soft[c]);
                    }
                    if voicing.rocker.medium {
                        shaped += 0.42 * (self.r_mid_hi[c] - self.r_mid_lo[c]);
                    }
                    if voicing.rocker.treble {
                        shaped += 0.45 * (self.r_treb_hi[c] - self.r_treb_lo[c]);
                    }
                    if voicing.rocker.brilliant {
                        shaped += 0.50 * (x - self.r_bril_lp[c]);
                    }
                    x = shaped;
                }
                self.low[c] += low * (x - self.low[c]);
                self.high[c] += high * (x - self.high[c]);
                let y = x + bass_amt * self.low[c] + treble_amt * (x - self.high[c]);
                out[c] = y * mix(sides[c], self.sides[c]);
            }
            let (l, r) = (out[0], out[1]);
            let over = fabsf(l).max(fabsf(r));
            if over >= self.peak {
                (self.peak, self.hold) = (over, hold);
            } else if self.hold > 0 {
                self.hold -= 1;
            } else {
                self.peak = (self.peak * release).max(CEILING);
            }
            // Exactly 1 while nothing passes the ceiling: then the output is the same to the bit.
            let target = CEILING / self.peak;
            self.duck = if target < self.duck { self.duck + (target - self.duck) * attack } else { target };
            left[i] = bound(l * self.duck);
            right[i] = bound(r * self.duck);
        }
        let mut left_over = 0.0f32;
        for c in 0..2 {
            left_over += fabsf(self.low[c])
                + fabsf(self.high[c])
                + fabsf(self.dc[c])
                + fabsf(self.v_hp[c])
                + fabsf(self.v_lp[c])
                + fabsf(self.v_body[c])
                + fabsf(self.v_mid_lo[c])
                + fabsf(self.v_mid_hi[c])
                + fabsf(self.v_pres_lo[c])
                + fabsf(self.v_pres_hi[c])
                + fabsf(self.r_soft[c])
                + fabsf(self.r_mid_lo[c])
                + fabsf(self.r_mid_hi[c])
                + fabsf(self.r_treb_lo[c])
                + fabsf(self.r_treb_hi[c])
                + fabsf(self.r_bril_lp[c])
                + self.history[c].iter().fold(0.0, |m, x| m + fabsf(*x));
        }
        if peak + left_over < SILENT {
            *self = Preamp { taps: self.taps, turn: self.turn, ..Preamp::new(self.rate) };
        }
    }

    /// Drive 0 leaves the signal alone. Per-kind asymmetric tube/transistor preamp saturation.
    fn drive(&mut self, bus: &mut [f32], kind: Kind, from: f32, step: f32) {
        if from == 0.0 && step == 0.0 {
            return;
        }
        let (push_scale, bias) = match kind {
            Kind::Tine => (16.0, 0.28),
            // Earlier asymmetric transistor/tube breakup for classic gritty reed soul bark.
            Kind::Reed => (22.0, 0.35),
            Kind::Clavinet => (14.0, 0.18),
        };
        for (i, x) in bus.iter_mut().enumerate() {
            let d = from + step * i as f32;
            let push = 1.0 + push_scale * d * d;
            // Louder than the push takes back, but not by much: the knob is for the color.
            let wet = warm_biased(push * *x, bias) * (1.0 + d) / push;
            *x += (4.0 * d).min(1.0) * (wet - *x);
        }
    }

    /// From twice the rate to the rate for channel `ch` (0: left, 1: right).
    fn halve(&mut self, ch: usize, bus: &[f32], out: &mut [f32]) {
        let mut line = [0.0f32; HISTORY + 2 * CHUNK];
        let line = &mut line[..HISTORY + bus.len()];
        line[..HISTORY].copy_from_slice(&self.history[ch]);
        line[HISTORY..].copy_from_slice(bus);
        for (i, y) in out.iter_mut().enumerate() {
            let middle = 2 * i + SIDE + 1;
            *y = 0.5 * line[middle];
            for k in (0..SIDE).step_by(2) {
                *y += self.taps[k] * (line[middle - k - 1] + line[middle + k + 1]);
            }
        }
        self.history[ch].copy_from_slice(&line[bus.len()..]);
    }
}

/// The sound of the action: dampers landing at key-off AND mechanical hammer/keybed impact at key-on.
pub struct Mechanics {
    rate: f32,
    // Key-off damper thump state.
    re: f32,
    im: f32,
    brush: f32,
    /// The brush's level, eased in, and its noise after the low-pass.
    eased: f32,
    felt: f32,
    // Key-on mechanical attack transient state (body thud oscillator + bandpass click burst).
    atk_re: f32,
    atk_im: f32,
    atk_click: f32,
    atk_lp: f32,
    atk_hp: f32,
    seed: u32,
}

impl Mechanics {
    pub fn new(rate: f32) -> Mechanics {
        Mechanics {
            rate,
            re: 0.0,
            im: 0.0,
            brush: 0.0,
            eased: 0.0,
            felt: 0.0,
            atk_re: 0.0,
            atk_im: 0.0,
            atk_click: 0.0,
            atk_lp: 0.0,
            atk_hp: 0.0,
            seed: 0x9e37_79b9,
        }
    }

    pub fn land(&mut self, level: f32) {
        self.re = if self.re < 0.0 { -hypotf(self.re, level) } else { hypotf(self.re, level) };
        self.brush = hypotf(self.brush, level);
    }

    /// Triggers a key-on mechanical impact (hammer thud + action click/snap), scaled by velocity and noise setting.
    pub fn strike(&mut self, thud: f32, click: f32) {
        self.atk_re = if self.atk_re < 0.0 { -hypotf(self.atk_re, thud) } else { hypotf(self.atk_re, thud) };
        self.atk_click = hypotf(self.atk_click, click);
    }

    pub fn quiet(&self) -> bool {
        self.brush == 0.0 && self.atk_click == 0.0 && self.atk_re == 0.0 && self.atk_im == 0.0
    }

    pub fn run(&mut self, t: &Thump, a: &Attack, out: &mut [f32]) {
        if self.quiet() {
            out.fill(0.0);
            return;
        }
        let keep = expf(-3.0 * LN_10 / (t.decay * self.rate));
        let turn = TAU * t.hz / self.rate;
        let (c, s) = (keep * cosf(turn), keep * sinf(turn));
        let (ease, cut) = (follow(400.0, self.rate), follow(t.noise_hz, self.rate));

        let ath_keep = expf(-3.0 * LN_10 / (a.thud_decay * self.rate));
        let ath_turn = TAU * a.thud_hz / self.rate;
        let (ac, as_) = (ath_keep * cosf(ath_turn), ath_keep * sinf(ath_turn));
        let acl_keep = expf(-3.0 * LN_10 / (a.click_decay * self.rate));
        let (cl_lo, cl_hi) = (follow(a.click_lo_hz, self.rate), follow(a.click_hi_hz, self.rate));

        for y in out.iter_mut() {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 17;
            self.seed ^= self.seed << 5;
            let white = self.seed as i32 as f32 * (1.0 / 2_147_483_648.0);

            // Key-off damper thump + felt brush.
            self.eased += ease * (self.brush - self.eased);
            self.brush *= keep;
            self.felt += cut * (white * self.eased - self.felt);
            (self.re, self.im) = (self.re * c - self.im * s, self.re * s + self.im * c);

            // Key-on body thud + bandpass-shaped mechanical click.
            (self.atk_re, self.atk_im) = (self.atk_re * ac - self.atk_im * as_, self.atk_re * as_ + self.atk_im * ac);
            self.atk_click *= acl_keep;
            let burst = white * self.atk_click;
            self.atk_lp += cl_hi * (burst - self.atk_lp);
            self.atk_hp += cl_lo * (self.atk_lp - self.atk_hp);
            let click_out = self.atk_lp - self.atk_hp;

            *y = self.im + self.felt + self.atk_im + click_out;
        }
        let energy = self.brush
            + self.eased
            + fabsf(self.re)
            + fabsf(self.im)
            + fabsf(self.felt)
            + fabsf(self.atk_re)
            + fabsf(self.atk_im)
            + self.atk_click
            + fabsf(self.atk_lp)
            + fabsf(self.atk_hp);
        if energy < SILENT {
            *self = Mechanics { seed: self.seed, ..Mechanics::new(self.rate) };
        }
    }
}
