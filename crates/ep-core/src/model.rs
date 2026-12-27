// SPDX-License-Identifier: AGPL-3.0-or-later
//! What an instrument is made of: the values the engine plays, and the built-in Oscairn model of each Type.

/// The most modes one note has, in whole SIMD groups of four.
pub const MODES: usize = 24;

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

/// The mechanical impact at key-on: a low body thud and a short filtered hammer/action click.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Attack {
    /// Low body thud gain.
    pub thud_level: f32,
    /// Low body thud center pitch, Hz, and its -60 dB decay time, s.
    pub thud_hz: f32,
    pub thud_decay: f32,
    /// High mechanical click/snap gain.
    pub click_level: f32,
    /// Bandpass-shaped click corner frequencies (low-cut and high-cut), Hz, and -60 dB decay time, s.
    pub click_lo_hz: f32,
    pub click_hi_hz: f32,
    pub click_decay: f32,
}

/// Named preamp/speaker cabinet voicing preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cabinet {
    Suitcase4x10 = 0,
    Twin = 1,
    Wurli200a = 2,
    ClavinetD6 = 3,
    Direct = 4,
}

/// Data-driven preamp/speaker cabinet voicing filter curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CabinetCurve {
    /// False for flat DI bypass (`Direct`: DC-blocked only).
    pub enabled: bool,
    /// High-pass corner frequency, Hz.
    pub hp_hz: f32,
    /// Low-pass speaker rolloff frequency, Hz.
    pub lp_hz: f32,
    /// Low-end body shelf frequency, Hz, and gain (0 = off).
    pub body_hz: f32,
    pub body_gain: f32,
    /// Midrange band low/high corners, Hz, and gain (negative = scoop, positive = boost, 0 = off).
    pub mid_lo_hz: f32,
    pub mid_hi_hz: f32,
    pub mid_gain: f32,
    /// Presence/chime band low/high corners, Hz, and gain (0 = off).
    pub pres_lo_hz: f32,
    pub pres_hi_hz: f32,
    pub pres_gain: f32,
}

impl CabinetCurve {
    /// Flat DI bypass (DC-blocked only).
    pub const DIRECT: CabinetCurve = CabinetCurve {
        enabled: false,
        hp_hz: 20.0,
        lp_hz: 20000.0,
        body_hz: 125.0,
        body_gain: 0.0,
        mid_lo_hz: 280.0,
        mid_hi_hz: 750.0,
        mid_gain: 0.0,
        pres_lo_hz: 1500.0,
        pres_hi_hz: 3800.0,
        pres_gain: 0.0,
    };
}

impl Cabinet {
    pub const ALL: [Cabinet; 5] = [Cabinet::Suitcase4x10, Cabinet::Twin, Cabinet::Wurli200a, Cabinet::ClavinetD6, Cabinet::Direct];

    /// The built-in [`CabinetCurve`] for this named preset.
    pub const fn curve(self) -> CabinetCurve {
        match self {
            Cabinet::Suitcase4x10 => CabinetCurve {
                enabled: true,
                hp_hz: 38.0,
                lp_hz: 5200.0,
                body_hz: 125.0,
                body_gain: 0.24,
                mid_lo_hz: 280.0,
                mid_hi_hz: 750.0,
                mid_gain: -0.16,
                pres_lo_hz: 1500.0,
                pres_hi_hz: 3800.0,
                pres_gain: 0.14,
            },
            Cabinet::Twin => CabinetCurve {
                enabled: true,
                hp_hz: 55.0,
                lp_hz: 7200.0,
                body_hz: 125.0,
                body_gain: 0.0,
                mid_lo_hz: 280.0,
                mid_hi_hz: 750.0,
                mid_gain: -0.28,
                pres_lo_hz: 2000.0,
                pres_hi_hz: 4800.0,
                pres_gain: 0.24,
            },
            Cabinet::Wurli200a => CabinetCurve {
                enabled: true,
                hp_hz: 100.0,
                lp_hz: 3800.0,
                body_hz: 125.0,
                body_gain: 0.0,
                mid_lo_hz: 580.0,
                mid_hi_hz: 1450.0,
                mid_gain: 0.62,
                pres_lo_hz: 1500.0,
                pres_hi_hz: 3800.0,
                pres_gain: 0.0,
            },
            Cabinet::ClavinetD6 => CabinetCurve {
                enabled: true,
                hp_hz: 80.0,
                lp_hz: 9500.0,
                body_hz: 125.0,
                body_gain: 0.0,
                mid_lo_hz: 280.0,
                mid_hi_hz: 750.0,
                mid_gain: 0.0,
                pres_lo_hz: 1100.0,
                pres_hi_hz: 3600.0,
                pres_gain: 0.32,
            },
            Cabinet::Direct => CabinetCurve::DIRECT,
        }
    }
}

/// The tremolo modulation waveform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TremoloShape {
    OpticalSuitcase = 0,
    OpticalReed = 1,
    Sine = 2,
    Triangle = 3,
    Square = 4,
}

/// Clavinet D6 dual-pickup selector (`CB`, `CA`, `DB`, `DA`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClavinetPickup {
    /// Both pickups in phase (classic full funk comb).
    Cb = 0,
    /// Lower (bridge) pickup only (bright, nasal twang).
    Ca = 1,
    /// Both pickups out of phase (hollow mid-scooped comb).
    Db = 2,
    /// Upper (neck) pickup only (warm, round fundamental).
    Da = 3,
}

impl ClavinetPickup {
    pub const ALL: [ClavinetPickup; 4] = [ClavinetPickup::Cb, ClavinetPickup::Ca, ClavinetPickup::Db, ClavinetPickup::Da];
    pub const NAMES: [&'static str; 4] = ["CB", "CA", "DB", "DA"];

    pub fn from_value(value: f32) -> ClavinetPickup {
        ClavinetPickup::ALL[(value.max(0.0) as usize).min(3)]
    }
}

/// Clavinet D6 4-band passive rocker EQ switches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClavinetRocker {
    pub brilliant: bool,
    pub treble: bool,
    pub medium: bool,
    pub soft: bool,
}

impl ClavinetRocker {
    pub const OFF: ClavinetRocker = ClavinetRocker { brilliant: false, treble: false, medium: false, soft: false };

    pub fn any(&self) -> bool {
        self.brilliant || self.treble || self.medium || self.soft
    }

    pub fn combine(self, other: ClavinetRocker) -> ClavinetRocker {
        ClavinetRocker {
            brilliant: self.brilliant || other.brilliant,
            treble: self.treble || other.treble,
            medium: self.medium || other.medium,
            soft: self.soft || other.soft,
        }
    }
}

/// Clavinet D6 pickup selector, rocker EQ defaults, and mute bar engagement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clavinet {
    pub pickup: ClavinetPickup,
    pub rocker: ClavinetRocker,
    /// Yarn mute bar engagement: 0.0 = open strings, 1.0 = fully muted staccato.
    pub mute: f32,
}

impl Clavinet {
    pub const DEFAULT: Clavinet = Clavinet { pickup: ClavinetPickup::Cb, rocker: ClavinetRocker::OFF, mute: 0.0 };
}

/// Optional per-key voicing offset (tuning, level, bell/brightness, pickup bark).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyVoicing {
    /// Pitch offset in cents (-100 to +100).
    pub tune_cents: f32,
    /// Output level offset in dB (-24 to +24).
    pub level_db: f32,
    /// Upper-mode bell/brightness offset in dB (-24 to +24).
    pub bell_db: f32,
    /// Pickup reach/bark offset in dB (-24 to +24).
    pub bark_db: f32,
}

impl KeyVoicing {
    pub const NEUTRAL: KeyVoicing = KeyVoicing { tune_cents: 0.0, level_db: 0.0, bell_db: 0.0, bark_db: 0.0 };
}

/// Normalized dual-pickup comb response for a Clavinet string at harmonic `n` (1.0 at fundamental).
pub fn clavinet_comb(pickup: ClavinetPickup, harmonic: f32) -> f32 {
    const BRIDGE: f32 = core::f32::consts::PI / 9.0;
    const NECK: f32 = core::f32::consts::PI / 4.35;
    let raw = |n: f32| match pickup {
        ClavinetPickup::Cb => 0.78 * libm::sinf(n * BRIDGE) + 0.44 * libm::sinf(n * NECK),
        ClavinetPickup::Ca => libm::sinf(n * BRIDGE),
        ClavinetPickup::Db => 0.78 * libm::sinf(n * BRIDGE) - 0.68 * libm::sinf(n * NECK),
        ClavinetPickup::Da => libm::sinf(n * NECK),
    };
    let base = raw(1.0);
    if libm::fabsf(base) < 1e-4 {
        raw(harmonic)
    } else {
        raw(harmonic) / base
    }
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
    pub attack: Attack,
    pub cabinet: CabinetCurve,
    pub tremolo_shape: TremoloShape,
    /// Optional model-specified stereo/mono tremolo mode; `None` follows the player's Tremolo Mode setting.
    pub tremolo_stereo: Option<bool>,
    pub clavinet: Clavinet,
    /// The gain of all its notes.
    pub level: f32,
}

const UNUSED: Mode = Mode { ratio: 1.0, level: 0.0, decay: 1.0 };

const fn mode(ratio: f32, level: f32, decay: f32) -> Mode {
    Mode { ratio, level, decay }
}

impl Model {
    /// The built-in Oscairn model of a Type, grounded in beam/string mechanics and published electromechanical
    /// piano measurements (cantilever tine + tone-bar coupling, electrostatic comb-slot reeds, dual-pickup strings).
    pub fn built_in(kind: Kind) -> Model {
        let mut modes = [UNUSED; MODES];
        match kind {
            // Clamped cantilever tine with tuning mass (1, 6.52, 18.71, 37.3) coupled to an asymmetric tone bar:
            // the coupled bar doublet (1.0011) creates gentle organic sustain beating, plus free-bar modes (2.76, 5.40).
            Kind::Tine => {
                let tine = [
                    mode(1.0, 1.0, 1.0),
                    mode(1.0011, 0.17, 0.24),
                    mode(2.76, 0.018, 0.032),
                    mode(5.40, 0.011, 0.022),
                    mode(6.52, 0.13, 0.022),
                    mode(18.71, 0.015, 0.009),
                    mode(37.3, 0.0035, 0.005),
                ];
                modes[..tine.len()].copy_from_slice(&tine);
                Model {
                    kind,
                    modes,
                    decay: [34.0, 5.2],
                    contact: 0.72,
                    reach: 1.44,
                    offset: 0.54,
                    corner: 0.0,
                    damper: 0.12,
                    thump: Thump { level: 0.004, hz: 95.0, decay: 0.028, noise_hz: 500.0 },
                    // Warm neoprene hammer-tip thud (~190 Hz) + woody keybed/neoprene click (~950-2200 Hz).
                    attack: Attack {
                        thud_level: 0.016,
                        thud_hz: 190.0,
                        thud_decay: 0.020,
                        click_level: 0.026,
                        click_lo_hz: 900.0,
                        click_hi_hz: 2200.0,
                        click_decay: 0.008,
                    },
                    cabinet: Cabinet::Suitcase4x10.curve(),
                    tremolo_shape: TremoloShape::OpticalSuitcase,
                    tremolo_stereo: None,
                    clavinet: Clavinet::DEFAULT,
                    level: 0.34,
                }
            }
            // Tapered flat steel cantilever reed with solder tuning tip; rich harmonics emerge from the electrostatic
            // comb-slot pickup nonlinearity.
            Kind::Reed => {
                let reed = [mode(1.0, 1.0, 1.0), mode(6.80, 0.11, 0.022), mode(20.5, 0.024, 0.010), mode(41.4, 0.007, 0.005)];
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
                    // Crisp wooden hammer action knock (~290 Hz) + reed-bar mechanical clatter (~1.5-3.5 kHz).
                    attack: Attack {
                        thud_level: 0.018,
                        thud_hz: 290.0,
                        thud_decay: 0.015,
                        click_level: 0.036,
                        click_lo_hz: 1500.0,
                        click_hi_hz: 3500.0,
                        click_decay: 0.006,
                    },
                    cabinet: Cabinet::Wurli200a.curve(),
                    tremolo_shape: TremoloShape::OpticalReed,
                    tremolo_stereo: None,
                    clavinet: Clavinet::DEFAULT,
                    level: 0.52,
                }
            }
            // Tangent-struck stiff string heard by dual pickups (bridge ~1/9, neck ~1/4.35) creating the classic
            // hollow nasal midrange comb scoop alongside 24 harmonics of bright funk twang.
            Kind::Clavinet => {
                for (i, m) in modes.iter_mut().enumerate() {
                    let n = (i + 1) as f32;
                    let level = clavinet_comb(ClavinetPickup::Cb, n) / n;
                    // Slightly stiff string inharmonicity and progressive high-partial damping.
                    let ratio = n * libm::sqrtf(1.0 + 2.2e-4 * n * n);
                    let decay = 1.0 / (1.0 + 0.085 * n + 0.002 * n * n);
                    *m = mode(ratio, if libm::fabsf(level) < 1e-3 { 0.0 } else { level }, decay);
                }
                Model {
                    kind,
                    modes,
                    decay: [9.0, 1.2],
                    contact: 0.24,
                    reach: 0.25,
                    offset: 0.6,
                    corner: 0.0,
                    damper: 0.048,
                    // Prominent yarn-damper release clack at key-off.
                    thump: Thump { level: 0.0062, hz: 250.0, decay: 0.018, noise_hz: 2300.0 },
                    // Sharp rubber-tangent anvil snap (~2-5 kHz) + tight body knock.
                    attack: Attack {
                        thud_level: 0.014,
                        thud_hz: 330.0,
                        thud_decay: 0.011,
                        click_level: 0.055,
                        click_lo_hz: 2000.0,
                        click_hi_hz: 5200.0,
                        click_decay: 0.0045,
                    },
                    cabinet: Cabinet::ClavinetD6.curve(),
                    tremolo_shape: TremoloShape::Sine,
                    tremolo_stereo: None,
                    clavinet: Clavinet::DEFAULT,
                    level: 0.052,
                }
            }
        }
    }
}
