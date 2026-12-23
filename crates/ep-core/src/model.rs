// SPDX-License-Identifier: AGPL-3.0-or-later
//! What an instrument is made of: the values the engine plays, and the built-in Oscairn model of each Type.

/// The most modes one note has, in whole SIMD groups of four.
pub const MODES: usize = 12;

/// The vibrating part. The numbers are the Type parameter's values and a model item's `info.fits.type`: permanent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Tine = 0,
    Reed = 1,
    Clavinet = 2,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Tine, Kind::Reed, Kind::Clavinet];
    pub const NAMES: [&'static str; 3] = ["Tine", "Reed", "Clavinet"];

    /// The Type parameter's value as a kind; anything out of range is the nearest.
    pub fn from_value(value: f32) -> Kind {
        Kind::ALL[(value.max(0.0) as usize).min(2)]
    }
}

/// One mode of vibration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mode {
    /// Its frequency over the note's.
    pub ratio: f32,
    /// How far an ideal impulse moves it, over the first mode; 0: unused.
    pub level: f32,
    /// Its decay time over the note's.
    pub decay: f32,
}

/// The sound of the damper landing at key-off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thump {
    pub level: f32,
    /// The knock's pitch, Hz, and its decay time to -60 dB, s.
    pub hz: f32,
    pub decay: f32,
    /// Where the felt's noise is cut, Hz.
    pub noise_hz: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Model {
    pub kind: Kind,
    pub modes: [Mode; MODES],
    /// The note's decay time to -60 dB, s, at the lowest and the highest key of an 88-key keyboard.
    pub decay: [f32; 2],
    /// How long the hammer touches, ms, at middle C and full velocity.
    pub contact: f32,
    /// How far a full strike at middle C moves the part, in pickup widths: what makes it bark.
    pub reach: f32,
    /// Where the part rests beside the pickup's axis, in pickup widths. On the axis only even harmonics are left.
    pub offset: f32,
    /// 0: a magnetic pickup, which hears the change of flux. Else an electrostatic one, which hears the gap itself
    /// above this frequency, Hz.
    pub corner: f32,
    /// The damped decay time to -60 dB, s.
    pub damper: f32,
    pub thump: Thump,
    /// The gain of all its notes.
    pub level: f32,
}

const UNUSED: Mode = Mode { ratio: 1.0, level: 0.0, decay: 1.0 };

const fn mode(ratio: f32, level: f32, decay: f32) -> Mode {
    Mode { ratio, level, decay }
}

impl Model {
    /// The built-in Oscairn model of a Type. The ratios are beam and string theory's. The rest are plausible values
    /// checked by the tests: none is a measurement of an instrument, and none has been tuned by ear yet.
    pub fn built_in(kind: Kind) -> Model {
        let mut modes = [UNUSED; MODES];
        match kind {
            // A clamped beam with a tuning mass of a tenth of its own (1, 6.52, 18.71, 37.3), coupled to a tone bar:
            // the bar's own copy of the note, a little apart, and its next two modes as a free bar (2.76, 5.40).
            Kind::Tine => {
                let tine = [
                    mode(1.0, 1.0, 1.0),
                    mode(1.0012, 0.16, 0.22),
                    mode(2.76, 0.014, 0.028),
                    mode(5.40, 0.009, 0.020),
                    mode(6.52, 0.12, 0.020),
                    mode(18.71, 0.016, 0.009),
                    mode(37.3, 0.004, 0.005),
                ];
                modes[..tine.len()].copy_from_slice(&tine);
                Model {
                    kind,
                    modes,
                    decay: [34.0, 5.5],
                    contact: 0.72,
                    reach: 1.44,
                    offset: 0.54,
                    corner: 0.0,
                    damper: 0.12,
                    thump: Thump { level: 0.004, hz: 95.0, decay: 0.028, noise_hz: 500.0 },
                    level: 0.34,
                }
            }
            // A clamped beam with a heavier tip, a fifth of its own mass. Its harmonics come from the comb-slot pickup.
            Kind::Reed => {
                let reed = [mode(1.0, 1.0, 1.0), mode(6.80, 0.11, 0.022), mode(20.5, 0.025, 0.010), mode(41.4, 0.008, 0.005)];
                modes[..reed.len()].copy_from_slice(&reed);
                Model {
                    kind,
                    modes,
                    decay: [14.0, 1.8],
                    contact: 0.55,
                    reach: 1.65,
                    offset: 0.48,
                    corner: 90.0,
                    damper: 0.09,
                    thump: Thump { level: 0.004, hz: 140.0, decay: 0.026, noise_hz: 580.0 },
                    level: 0.52,
                }
            }
            // A string struck at its end, so every harmonic moves as 1/n, heard by a pickup at a ninth of its length.
            Kind::Clavinet => {
                const PICKUP: f32 = core::f32::consts::PI / 9.0;
                for (i, m) in modes.iter_mut().enumerate() {
                    let n = (i + 1) as f32;
                    let level = libm::sinf(n * PICKUP) / (n * libm::sinf(PICKUP));
                    // The harmonics of a slightly stiff string; the one with a node at the pickup is not heard.
                    *m = mode(n * libm::sqrtf(1.0 + 2e-4 * n * n), if level.abs() < 1e-3 { 0.0 } else { level }, 1.0 / (1.0 + 0.12 * n));
                }
                Model {
                    kind,
                    modes,
                    decay: [9.0, 1.2],
                    contact: 0.25,
                    reach: 0.25,
                    offset: 0.6,
                    corner: 0.0,
                    damper: 0.05,
                    thump: Thump { level: 0.005, hz: 210.0, decay: 0.022, noise_hz: 1800.0 },
                    level: 0.05,
                }
            }
        }
    }
}
