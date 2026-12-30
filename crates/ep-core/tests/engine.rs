// SPDX-License-Identifier: AGPL-3.0-or-later
//! The engine, by what it sounds like.

use oscairn_ep_core::{Engine, Kind, Note, Settings, MAX_POLYPHONY};
use std::f64::consts::TAU;

const RATE: f32 = 48000.0;

fn note(key: i16) -> Note {
    Note { id: i32::from(key), port: 0, channel: 0, key }
}

struct Rig {
    engine: Engine,
    ended: Vec<i32>,
}

impl Rig {
    fn new(settings: Settings) -> Rig {
        Rig { engine: Engine::new(RATE, settings), ended: Vec::new() }
    }
    fn on(&mut self, key: i16, velocity: f32) {
        let ended = &mut self.ended;
        self.engine.note_on(note(key), velocity, |n| ended.push(n.id));
    }
    /// Renders in blocks of 128 frames.
    fn stereo(&mut self, seconds: f32) -> (Vec<f32>, Vec<f32>) {
        let frames = (seconds * RATE) as usize;
        let (mut left, mut right) = (vec![9.0; frames], vec![9.0; frames]);
        for (l, r) in left.chunks_mut(128).zip(right.chunks_mut(128)) {
            let ended = &mut self.ended;
            self.engine.render(l, r, |n| ended.push(n.id));
        }
        assert!(left.iter().chain(&right).all(|x| x.is_finite() && !x.is_subnormal()));
        (left, right)
    }
    fn play(&mut self, seconds: f32) -> Vec<f32> {
        self.stereo(seconds).0
    }
}

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|x| x * x).sum::<f32>() / x.len() as f32).sqrt()
}

fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0.0, |m, x| m.max(x.abs()))
}

/// The steepest step from one sample to the next: a click is steeper than the sound around it.
fn slope(x: &[f32]) -> f32 {
    x.windows(2).fold(0.0, |m, w| m.max((w[1] - w[0]).abs()))
}

/// The level of one frequency under a Hann window.
fn partial(x: &[f32], hz: f64) -> f64 {
    let n = x.len() as f64;
    let (mut re, mut im) = (0.0, 0.0);
    for (i, &x) in x.iter().enumerate() {
        let i = i as f64;
        let y = f64::from(x) * (0.5 - 0.5 * (TAU * i / n).cos());
        let at = TAU * hz * i / f64::from(RATE);
        re += y * at.cos();
        im += y * at.sin();
    }
    re.hypot(im) * 4.0 / n
}

fn hz(key: i16) -> f64 {
    440.0 * 2f64.powf((f64::from(key) - 69.0) / 12.0)
}

fn of(kind: Kind) -> Settings {
    Settings { kind, noise: 0.0, ..Settings::default() }
}

#[test]
fn every_type_sounds_in_tune_and_dies_away_to_silence() {
    for kind in Kind::ALL {
        for key in [21, 45, 60, 84, 108] {
            let mut rig = Rig::new(of(kind));
            rig.on(key, 0.8);
            // A quarter tone at the lowest key is under 1 Hz: that takes seconds to tell.
            let x = rig.play(if key < 40 { 4.0 } else { 1.0 });
            assert!((0.02..1.0).contains(&peak(&x)), "{kind:?} {key}: peak {}", peak(&x));
            // The note's own frequency (or its octave: a hard strike's flux peaks twice a turn) stands out between
            // its neighbors a quarter tone away.
            let x = &x[2400..];
            let near = |f: f64| (partial(x, f * hz(key)), partial(x, 2.0 * f * hz(key)));
            let (here, sharp, flat) = (near(1.0), near(1.0293), near(0.9715));
            assert!(here.0 > 4.0 * sharp.0.max(flat.0) && here.1 > 4.0 * sharp.1.max(flat.1), "{kind:?} {key}: {here:?} {sharp:?} {flat:?}");
            rig.engine.note_off(note(key), 0.0);
            rig.play(2.0);
            assert_eq!(rig.ended, [i32::from(key)], "{kind:?} {key}");
            assert!(rig.engine.quiet(), "{kind:?} {key}");
            assert_eq!(peak(&rig.play(0.1)), 0.0);
        }
    }
}

#[test]
fn the_types_differ() {
    let tail = |kind| {
        let mut rig = Rig::new(of(kind));
        rig.on(48, 0.8);
        let x = rig.play(3.0);
        rms(&x[130_000..]) / rms(&x[..4800])
    };
    let [tine, reed, clavinet] = Kind::ALL.map(tail);
    assert!(tine > 1.8 * reed && tine > 4.0 * clavinet, "{tine} {reed} {clavinet}");
}

/// How much of a note is above its fundamental.
fn brightness(settings: Settings, key: i16, velocity: f32) -> f64 {
    let mut rig = Rig::new(settings);
    rig.on(key, velocity);
    let x = &rig.play(0.25)[480..];
    let harmonics: f64 = (2..=9).map(|h| partial(x, f64::from(h) * hz(key)).powi(2)).sum();
    harmonics.sqrt() / partial(x, hz(key))
}

#[test]
fn a_harder_strike_is_louder_and_barks() {
    for kind in Kind::ALL {
        let mut before = 0.0;
        for step in 1..=127 {
            let mut rig = Rig::new(of(kind));
            rig.on(52, step as f32 / 127.0);
            let now = rms(&rig.play(0.2));
            assert!(now > before, "{kind:?}: velocity {step} is no louder than the one below");
            before = now;
        }
    }
    for (kind, times) in [(Kind::Tine, 5.0), (Kind::Reed, 4.0)] {
        let [soft, middle, hard] = [0.2, 0.6, 1.0].map(|v| brightness(of(kind), 45, v));
        assert!(soft < middle && middle < hard && hard > times * soft, "{kind:?}: {soft} {middle} {hard}");
    }
}

#[test]
fn the_pickup_sets_the_bark_and_the_octave() {
    let at = |distance, symmetry| brightness(Settings { pickup_distance: distance, pickup_symmetry: symmetry, ..of(Kind::Tine) }, 45, 0.7);
    assert!(at(0.1, 0.5) > 1.5 * at(0.5, 0.5) && at(0.5, 0.5) > 1.5 * at(0.9, 0.5), "a close pickup barks more");
    // On the tine's axis the flux peaks twice a turn: the octave is what is left.
    assert!(at(0.5, 0.0) > 3.0 * at(0.5, 0.5), "a centered pickup hears the octave");
}

#[test]
fn bell_and_hardness_bring_out_the_upper_modes() {
    let bell = |bell, hardness| {
        let mut rig = Rig::new(Settings { bell, hardness, ..of(Kind::Tine) });
        rig.on(60, 0.5);
        let x = &rig.play(0.2)[480..];
        partial(x, 6.52 * hz(60)) / partial(x, hz(60))
    };
    assert!(bell(1.0, 0.5) > 3.0 * bell(0.5, 0.5) && bell(0.5, 0.5) > 3.0 * bell(0.2, 0.5));
    assert!(bell(0.5, 0.9) > 1.2 * bell(0.5, 0.5) && bell(0.5, 0.5) > 1.2 * bell(0.5, 0.1));
}

/// The level a note has left half a second after its key came up, over what it had.
fn left_over(pedal: impl Fn(&mut Rig)) -> f32 {
    let mut rig = Rig::new(of(Kind::Tine));
    rig.on(50, 0.7);
    let before = rms(&rig.play(0.2)[4800..]);
    pedal(&mut rig);
    rig.play(0.5);
    rms(&rig.play(0.1)) / before
}

#[test]
fn the_pedal_holds_halves_and_catches() {
    let off = |rig: &mut Rig| rig.engine.note_off(note(50), 0.0);
    let held = left_over(|_| ());
    let pedaled = left_over(|rig| {
        rig.engine.pedal(1.0);
        off(rig);
    });
    let half = left_over(|rig| {
        rig.engine.pedal(0.55);
        off(rig);
    });
    let caught = left_over(|rig| {
        off(rig);
        rig.play(0.03);
        rig.engine.pedal(1.0);
    });
    let released = left_over(|rig| {
        rig.engine.pedal(1.0);
        off(rig);
        rig.engine.pedal(0.0);
    });
    let damped = left_over(off);
    assert!((pedaled / held - 1.0).abs() < 1e-3, "{pedaled} {held}");
    assert!(half < 0.8 * pedaled && half > 10.0 * damped, "{pedaled} {half} {damped}");
    assert!(caught < pedaled && caught > 100.0 * damped, "{caught} {damped}");
    assert!(released < 1e-3 && damped < 1e-3, "{released} {damped}");
}

#[test]
fn the_damper_is_heard_landing_and_only_then() {
    // What the key-off noise adds in the 50 ms after the key comes up.
    let thump = |kind, noise, pedal| {
        let play = |noise| {
            let mut rig = Rig::new(Settings { noise, ..of(kind) });
            rig.on(60, 0.5);
            rig.engine.pedal(pedal);
            rig.play(0.2);
            rig.engine.note_off(note(60), 0.0);
            rig.play(0.05)
        };
        let difference: Vec<f32> = play(noise).iter().zip(play(0.0)).map(|(a, b)| a - b).collect();
        peak(&difference)
    };
    for kind in Kind::ALL {
        let mid = thump(kind, 0.5, 0.0);
        assert!(mid > 0.0008 && mid < 0.015, "{kind:?}: {mid}");
        assert!(thump(kind, 1.0, 0.0) > 1.5 * mid, "{kind:?}");
        assert!(thump(kind, 1.0, 1.0) < 1e-6, "{kind:?}: the pedal holds the damper off");
    }
}

#[test]
fn the_tremolo_pans_in_stereo_and_pulses_in_mono() {
    let play = |stereo, depth| {
        let mut rig = Rig::new(Settings { tremolo_depth: depth, tremolo_rate: 4.0, tremolo_stereo: stereo, ..of(Kind::Tine) });
        rig.on(60, 0.7);
        let (left, right) = rig.stereo(1.0);
        // The level in 20 ms windows.
        let level = |x: &[f32]| x[9600..].chunks(960).map(rms).collect::<Vec<_>>();
        (level(&left), level(&right))
    };
    let (left, right) = play(false, 1.0);
    assert_eq!(left, right);
    let swing = |x: &[f32]| x.iter().fold(0.0f32, |m, x| m.max(*x)) / x.iter().fold(9.0f32, |m, x| m.min(*x));
    assert!(swing(&left) > 5.0);
    let (left, right) = play(true, 1.0);
    let ratio: Vec<f32> = left.iter().zip(&right).map(|(l, r)| l / r).collect();
    assert!(ratio.iter().any(|r| *r > 5.0) && ratio.iter().any(|r| *r < 0.2), "{ratio:?}");
    let (left, right) = play(true, 0.0);
    assert_eq!(left, right);
    // The note's own decay.
    assert!(swing(&left) < 3.0);
}

#[test]
fn the_tone_controls_and_the_drive_work() {
    let play = |change: fn(&mut Settings)| {
        let mut s = of(Kind::Tine);
        change(&mut s);
        let mut rig = Rig::new(s);
        rig.on(40, 0.8);
        rig.play(0.5)[4800..].to_vec()
    };
    let (low, high) = (hz(40), 50.0 * hz(40));
    let plain = play(|_| ());
    assert!(partial(&play(|s| s.bass = 12.0), low) > 2.5 * partial(&plain, low));
    assert!(partial(&play(|s| s.bass = -12.0), low) < 0.5 * partial(&plain, low));
    assert!(partial(&play(|s| s.treble = 12.0), high) > 1.8 * partial(&plain, high));
    assert!(partial(&play(|s| s.treble = -12.0), high) < 0.6 * partial(&plain, high));
    let driven = play(|s| s.drive = 0.8);
    let crest = |x: &[f32]| peak(x) / rms(x);
    assert!(crest(&driven) < 0.9 * crest(&plain) && peak(&driven) < 1.0, "{} {}", crest(&driven), crest(&plain));
    assert!((rms(&play(|s| s.level = -6.0)) / rms(&plain) - 0.501).abs() < 0.01);
}

#[test]
fn stealing_moving_the_pickup_and_ending_make_no_click() {
    for kind in Kind::ALL {
        let start = || {
            let mut rig = Rig::new(Settings { polyphony: 1, ..of(kind) });
            rig.on(40, 0.7);
            rig.play(0.5);
            rig
        };
        let steepest = slope(&start().play(0.05));
        let quiet = |what: &str, act: fn(&mut Rig)| {
            let mut rig = start();
            let last = rig.play(0.01)[479];
            act(&mut rig);
            let mut x = vec![last];
            x.extend(rig.play(0.05));
            assert!(slope(&x) < 1.6 * steepest, "{kind:?}: {what}: {} over {steepest}", slope(&x));
        };
        quiet("a stolen note", |rig| rig.on(64, 0.02));
        quiet("a choked note", |rig| rig.engine.choke(note(40)));
        quiet("a key coming up", |rig| rig.engine.note_off(note(40), 0.0));
        quiet("the same key, softly", |rig| rig.on(40, 0.02));
    }
    // Every setting that sounding notes follow, thrown from one end to the other.
    let low = Settings { pickup_distance: 1.0, pickup_symmetry: 0.0, bass: -6.0, treble: -6.0, level: -6.0, ..of(Kind::Tine) };
    let high = Settings { pickup_distance: 0.2, pickup_symmetry: 1.0, bass: 6.0, treble: 6.0, level: 0.0, drive: 0.5, tremolo_depth: 0.8, ..low };
    let mut rig = Rig::new(high);
    rig.on(45, 0.7);
    let settled = slope(&rig.play(0.5)[4800..]);
    for s in [low, high, low, high] {
        rig.engine.set(s);
        let x = rig.play(0.1);
        assert!(slope(&x) < 1.6 * settled, "{} over {settled}", slope(&x));
    }
}

#[test]
fn notes_are_given_up_in_order_and_every_one_ends_once() {
    let mut rig = Rig::new(Settings { polyphony: 4, ..of(Kind::Tine) });
    rig.engine.pedal(1.0);
    for key in [40, 45, 50, 55] {
        rig.on(key, 0.8);
    }
    rig.engine.note_off(note(50), 0.0);
    rig.play(0.1);
    rig.on(60, 0.8);
    rig.play(0.01);
    assert_eq!(rig.ended, [50], "the released note goes before the held ones");
    rig.engine.set(Settings { polyphony: 2, ..of(Kind::Tine) });
    rig.play(0.01);
    assert_eq!(rig.engine.sounding(), 2, "a lower limit applies to what sounds");

    // More notes at one instant than there are voices.
    let mut rig = Rig::new(of(Kind::Reed));
    let mut sent = Vec::new();
    for i in 0..300 {
        let n = Note { id: 1000 + i, port: 0, channel: (i / 128) as i16, key: (i % 128) as i16 };
        let ended = &mut rig.ended;
        rig.engine.note_on(n, 0.9, |n| ended.push(n.id));
        sent.push(n.id);
    }
    rig.play(0.01);
    assert_eq!(rig.engine.sounding(), MAX_POLYPHONY);
    rig.engine.note_off(Note { id: -1, port: -1, channel: -1, key: -1 }, 0.0);
    rig.play(3.0);
    rig.ended.sort_unstable();
    assert_eq!(rig.ended, sent);
    assert!(rig.engine.quiet());
}

#[test]
fn a_new_type_leaves_the_sounding_note_alone() {
    let play = |change: bool| {
        let mut rig = Rig::new(of(Kind::Tine));
        rig.on(50, 0.7);
        rig.play(0.1);
        if change {
            rig.engine.set(of(Kind::Reed));
        }
        rig.play(0.2)
    };
    assert_eq!(play(true), play(false));
}

#[test]
fn a_pitch_is_the_same_at_every_rate_and_a_block_size_changes_nothing() {
    for rate in [44100.0f32, 96000.0] {
        let mut engine = Engine::new(rate, of(Kind::Tine));
        engine.note_on(note(69), 0.5, |_| ());
        let (mut left, mut right) = (vec![0.0; rate as usize], vec![0.0; rate as usize]);
        engine.render(&mut left, &mut right, |_| ());
        // `partial` counts in cycles of 48 kHz.
        let at = |f: f64| partial(&left[4800..], f * f64::from(RATE / rate));
        assert!(at(440.0) > 20.0 * at(445.0).max(at(435.0)), "{rate}");
    }
    let render = |size: usize| {
        let mut engine = Engine::new(RATE, Settings::default());
        engine.note_on(note(60), 0.8, |_| ());
        let (mut left, mut right) = (vec![0.0; 9600], vec![0.0; 9600]);
        for (l, r) in left.chunks_mut(size).zip(right.chunks_mut(size)) {
            engine.render(l, r, |_| ());
        }
        left
    };
    assert_eq!(render(9600), render(128));
}

#[test]
fn nothing_the_player_does_breaks_it() {
    let mut seed = 1u32;
    let mut next = |n: u32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) % n
    };
    let mut rig = Rig::new(Settings::default());
    for _ in 0..6000 {
        let key = next(128) as i16;
        match next(11) {
            0..=2 => rig.on(key, next(128) as f32 / 127.0),
            3..=4 => rig.engine.note_off(Note { id: -1, ..note(key) }, next(2) as f32),
            5 => rig.engine.pedal(next(128) as f32 / 127.0),
            6 => rig.engine.choke(Note { id: -1, ..note(key) }),
            7 => rig.engine.sostenuto(next(2) == 1),
            8 => rig.engine.pitch_bend(next(201) as f32 / 100.0 - 1.0),
            9 => {
                rig.engine.set_note_tuning(Note { id: -1, ..note(key) }, next(25) as f32 - 12.0);
                rig.engine.set_note_volume(Note { id: -1, ..note(key) }, next(11) as f32 / 10.0);
            }
            _ => {
                let mut unit = || next(5) as f32 / 4.0;
                let s = Settings {
                    hardness: unit(),
                    bell: unit(),
                    decay: unit(),
                    velocity: unit(),
                    pickup_distance: unit(),
                    pickup_symmetry: unit(),
                    damper: unit(),
                    noise: unit(),
                    drive: unit(),
                    bass: 30.0 * unit() - 15.0,
                    treble: 30.0 * unit() - 15.0,
                    tremolo_depth: unit(),
                    tremolo_rate: 0.1 + 11.0 * unit(),
                    tremolo_stereo: unit() > 0.5,
                    level: 12.0 * unit(),
                    kind: Kind::ALL[next(3) as usize],
                    polyphony: 1 + next(64) as usize,
                    pitch_bend_range: next(25) as f32,
                    clavinet_pickup: oscairn_ep_core::ClavinetPickup::ALL[next(4) as usize],
                    clavinet_mute: next(5) as f32 / 4.0,
                    clavinet_rocker: oscairn_ep_core::ClavinetRocker {
                        brilliant: next(2) == 1,
                        treble: next(2) == 1,
                        medium: next(2) == 1,
                        soft: next(2) == 1,
                    },
                    cabinet: match next(6) {
                        0 => None,
                        i => Some(oscairn_ep_core::Cabinet::ALL[(i - 1) as usize]),
                    },
                    tremolo_shape: match next(6) {
                        0 => None,
                        1 => Some(oscairn_ep_core::TremoloShape::OpticalSuitcase),
                        2 => Some(oscairn_ep_core::TremoloShape::OpticalReed),
                        3 => Some(oscairn_ep_core::TremoloShape::Sine),
                        4 => Some(oscairn_ep_core::TremoloShape::Triangle),
                        _ => Some(oscairn_ep_core::TremoloShape::Square),
                    },
                };
                rig.engine.set(s);
            }
        }
        let frames = 1 + next(200) as usize;
        let (mut left, mut right) = (vec![0.0f32; frames], vec![0.0f32; frames]);
        rig.engine.render(&mut left, &mut right, |_| ());
        // Loud at +15 dB of everything, but bounded, and never a denormal or worse.
        assert!(left.iter().chain(&right).all(|x| x.abs() < 1000.0 && !x.is_subnormal()));
    }
    rig.engine.reset();
    assert!(rig.engine.quiet());
}

fn db(ratio: f64) -> f64 {
    20.0 * ratio.max(1e-12).log10()
}

#[test]
fn chord_key_off_thump_is_subtle_and_scales_with_energy() {
    let chord = [56, 60, 63, 67];
    for kind in Kind::ALL {
        let mut single = Rig::new(Settings { kind, noise: 0.0, ..Settings::default() });
        single.on(60, 0.65);
        let mf_peak = peak(&single.play(0.2));

        let release = |noise, hold_secs| {
            let mut rig = Rig::new(Settings { kind, noise, ..Settings::default() });
            for &k in &chord {
                rig.on(k, 0.65);
            }
            rig.play(hold_secs);
            for &k in &chord {
                rig.engine.note_off(note(k), 0.0);
            }
            rig.play(0.08)
        };
        let fresh: Vec<f32> = release(0.5, 0.15).iter().zip(release(0.0, 0.15)).map(|(a, b)| a - b).collect();
        let decayed: Vec<f32> = release(0.5, 3.0).iter().zip(release(0.0, 3.0)).map(|(a, b)| a - b).collect();
        let fresh_peak = peak(&fresh);
        let decayed_peak = peak(&decayed);
        let margin_db = db(f64::from(mf_peak) / f64::from(fresh_peak));
        eprintln!("{kind:?} key-off: mf_peak={mf_peak:.4}, 4-note_thump={fresh_peak:.5} ({margin_db:.1} dB below mf), decayed_thump={decayed_peak:.5}");
        assert!(margin_db >= 18.0, "{kind:?}: 4-note chord key-off is only {margin_db:.1} dB below mf note");
        assert!(decayed_peak < fresh_peak, "{kind:?}: decayed release ({decayed_peak}) should be softer than fresh ({fresh_peak})");
    }
}

#[test]
fn tine_bell_decays_quickly_and_pickup_is_warm() {
    let mut rig = Rig::new(of(Kind::Tine));
    rig.on(60, 0.6);
    let x = rig.play(0.6);
    let f0 = hz(60);
    let f_bell = 6.52 * f0;
    // Attack window: 5..80 ms; sustain window after 0.35 s: 350..500 ms.
    let bell_attack = partial(&x[240..3840], f_bell);
    let bell_late = partial(&x[16800..24000], f_bell);
    let fund_late = partial(&x[16800..24000], f0);
    let bell_drop_db = db(bell_attack / bell_late);
    let bell_late_db = db(bell_late / fund_late);
    eprintln!("Tine bell 6.52x: drop_by_0.35s={bell_drop_db:.1} dB, late_vs_fund={bell_late_db:.1} dB");
    assert!(bell_drop_db > 18.0, "Tine 6.52x bell decayed only {bell_drop_db:.1} dB by 0.35 s");
    assert!(bell_late_db < -35.0, "Tine 6.52x bell still {bell_late_db:.1} dB at 0.35 s");

    let measure_h2 = |vel| {
        let mut r = Rig::new(of(Kind::Tine));
        r.on(60, vel);
        let y = r.play(0.3);
        let seg = &y[1440..12000];
        db(partial(seg, 2.0 * f0) / partial(seg, f0))
    };
    let h2_soft = measure_h2(0.5);
    let h2_mf = measure_h2(0.65);
    let h2_ff = measure_h2(0.95);
    eprintln!("Tine C4 H2/H1: vel=0.5 -> {h2_soft:.1} dB, vel=0.65 -> {h2_mf:.1} dB, vel=0.95 -> {h2_ff:.1} dB");
    assert!((-12.0..=-2.0).contains(&h2_mf), "Tine mf H2/H1 = {h2_mf:.1} dB");
    assert!(h2_ff > h2_mf + 4.0 && h2_mf > h2_soft + 3.0, "Tine H2 bark should grow strongly with velocity");
}

#[test]
fn reed_produces_woody_h2_bark_at_mf_to_ff() {
    let f0 = hz(60);
    let measure = |vel| {
        let mut r = Rig::new(of(Kind::Reed));
        r.on(60, vel);
        let y = r.play(0.3);
        let seg = &y[1440..12000];
        let h1 = partial(seg, f0);
        (db(partial(seg, 2.0 * f0) / h1), db(partial(seg, 3.0 * f0) / h1))
    };
    let (h2_p, h3_p) = measure(0.3);
    let (h2_mf, h3_mf) = measure(0.7);
    let (h2_ff, h3_ff) = measure(0.95);
    eprintln!("Reed C4: vel=0.3 H2={h2_p:.1} H3={h3_p:.1} | vel=0.7 H2={h2_mf:.1} H3={h3_mf:.1} | vel=0.95 H2={h2_ff:.1} H3={h3_ff:.1}");
    assert!((-15.0..=-8.0).contains(&h2_mf), "Reed vel=0.7 H2/H1 = {h2_mf:.1} dB (expected -15..-8 dB)");
    assert!(h2_ff > h2_mf && h3_ff > h3_mf + 3.0, "Reed bark (H2+H3) should grow at ff");
}

#[test]
fn pitch_bend_and_note_tuning_shift_frequency_without_clicks() {
    // Default range (2 semitones): A4 (69) bent full up -> B4 (71), full down -> G4 (67).
    let mut rig = Rig::new(of(Kind::Tine));
    rig.on(69, 0.7);
    let settled = slope(&rig.play(0.3)[4800..]);

    // Sudden full jump up: smooth, no click, lands at B4.
    rig.engine.pitch_bend(1.0);
    let bent_up = rig.play(0.4);
    assert!(slope(&bent_up) < 1.8 * settled, "pitch bend up clicked: {} over {settled}", slope(&bent_up));
    let tail = &bent_up[4800..];
    assert!(partial(tail, hz(71)) > 10.0 * partial(tail, hz(69)), "expected B4 after +2 st bend");

    // Sudden full jump down to -1.0: smooth, lands at G4.
    rig.engine.pitch_bend(-1.0);
    let bent_down = rig.play(0.4);
    assert!(slope(&bent_down) < 1.8 * settled, "pitch bend down clicked: {} over {settled}", slope(&bent_down));
    let tail = &bent_down[4800..];
    assert!(partial(tail, hz(67)) > 10.0 * partial(tail, hz(69)), "expected G4 after -2 st bend");

    // Range = 12 semitones: +1.0 bends A4 up an octave to A5 (81).
    rig.engine.set(Settings { pitch_bend_range: 12.0, ..of(Kind::Tine) });
    rig.engine.pitch_bend(1.0);
    let oct = rig.play(0.4);
    let tail = &oct[4800..];
    assert!(partial(tail, hz(81)) > 10.0 * partial(tail, hz(69)), "expected A5 after +12 st bend");

    // Range = 0 semitones: returns to A4 (69).
    rig.engine.set(Settings { pitch_bend_range: 0.0, ..of(Kind::Tine) });
    let zero = rig.play(0.4);
    let tail = &zero[4800..];
    assert!(partial(tail, hz(69)) > 10.0 * partial(tail, hz(81)), "expected A4 with 0 st range");

    // Per-note tuning shifts only the targeted note.
    let mut rig = Rig::new(of(Kind::Tine));
    rig.on(60, 0.7);
    rig.on(69, 0.7);
    rig.engine.set_note_tuning(note(69), 7.0); // A4 -> E5 (76)
    let x = rig.play(0.4);
    let tail = &x[4800..];
    assert!(partial(tail, hz(60)) > 10.0 * partial(tail, hz(67)), "C4 should stay unbent");
    assert!(partial(tail, hz(76)) > 10.0 * partial(tail, hz(69)), "A4 should shift to E5");
}

#[test]
fn sostenuto_latches_only_currently_held_notes() {
    let mut rig = Rig::new(of(Kind::Tine));
    // Strike and hold C3 (48).
    rig.on(48, 0.8);
    rig.play(0.1);
    // Press sostenuto while C3 is held, then release C3.
    rig.engine.sostenuto(true);
    rig.engine.note_off(note(48), 0.0);
    // Strike and release C#5 (73, non-harmonic with C3) AFTER sostenuto is already down (and send another sostenuto=true).
    rig.on(73, 0.8);
    rig.engine.sostenuto(true);
    rig.play(0.05);
    rig.engine.note_off(note(73), 0.0);
    // Wait for unlatched C#5 to damp out.
    let x = rig.play(0.8);
    let tail = &x[x.len() - 9600..];
    assert!(partial(tail, hz(48)) > 0.01, "sostenuto-latched C3 should still sound");
    assert!(partial(tail, hz(73)) < 0.001 * partial(tail, hz(48)), "post-sostenuto C#5 should have damped");
    // Release sostenuto: C3 now damps away and ends.
    rig.engine.sostenuto(false);
    rig.play(1.5);
    assert!(rig.engine.quiet(), "releasing sostenuto should let latched notes damp to silence");
}

#[test]
fn voice_limit_caps_polyphony_and_reports_active_notes() {
    let mut rig = Rig::new(of(Kind::Tine));
    for k in 48..56 {
        rig.on(k, 0.7);
    }
    rig.play(0.05);
    assert_eq!(rig.engine.sounding(), 8);
    assert_eq!(rig.engine.active_notes().count(), 8);

    // Host caps voices to 3: excess voices fade out cleanly.
    rig.engine.set_voice_limit(3);
    rig.play(0.02);
    assert_eq!(rig.engine.sounding(), 3);
    assert_eq!(rig.engine.active_notes().count(), 3);

    // Removing host cap restores full polyphony.
    rig.engine.set_voice_limit(0);
    for k in 60..66 {
        rig.on(k, 0.7);
    }
    rig.play(0.02);
    assert_eq!(rig.engine.sounding(), 9);
}

#[test]
fn sampled_and_hybrid_ep_models_play_through_preamp_pitch_bend_and_pedals() {
    use oscairn_ep_core::{LoadedModel, Model, SampleBank, SampleRegion, SourceKind};
    use oscairn_sample_playback::SampleView;
    use std::f64::consts::TAU;

    let make_view = |hz: f64, amp: f64| -> SampleView {
        let pcm: Vec<i16> = (0..48_000)
            .map(|i| {
                let t = i as f64 / f64::from(RATE);
                (amp * (-t * 1.2).exp() * (TAU * hz * t).sin() * 28_000.0) as i16
            })
            .collect();
        SampleView::whole(&pcm, 1, RATE).unwrap()
    };
    let region = |vel_lo, vel_hi, sample| SampleRegion {
        key_lo: 21,
        key_hi: 108,
        vel_lo,
        vel_hi,
        root: 69,
        transpose: 0,
        tune_cents: 0.0,
        gain: 1.0,
        start: 0,
        end: 0,
        loop_start: 0,
        loop_end: 0,
        looped: false,
        sample,
    };
    let bank = SampleBank { samples: vec![make_view(440.0, 0.3), make_view(440.0, 0.9)], regions: vec![region(1, 63, 0), region(64, 127, 1)], level: 0.8 };

    for source in [SourceKind::Sampled, SourceKind::Hybrid] {
        let mut rig = Rig::new(of(Kind::Tine));
        rig.engine.set_loaded_model(Some(Box::new(LoadedModel { model: Model::built_in(Kind::Tine), source, samples: Some(bank.clone()), voicing: None })));

        // Multi-velocity response.
        rig.on(69, 0.3);
        let soft = rms(&rig.play(0.15));
        rig.engine.reset();
        rig.on(69, 0.95);
        let loud = rms(&rig.play(0.15));
        assert!(soft > 0.01 && loud > soft * 1.5, "{source:?}: soft={soft} loud={loud}");

        // Pitch bend +2 semitones moves 440 Hz (A4) up to B4 (~493.88 Hz).
        rig.engine.pitch_bend(1.0);
        let bent = rig.play(0.35);
        let tail = &bent[4800..];
        let hz_a4 = 440.0;
        let hz_b4 = 440.0 * 2f64.powf(2.0 / 12.0);
        assert!(partial(tail, hz_b4) > 5.0 * partial(tail, hz_a4), "{source:?}: pitch bend failed");

        // Sustain pedal holds note on key-off; releasing pedal damps it.
        rig.engine.pitch_bend(0.0);
        rig.engine.pedal(1.0);
        rig.engine.note_off(Note { id: -1, ..note(69) }, 0.0);
        let held = rig.play(0.3);
        assert!(rms(&held[9600..]) > 0.01, "{source:?}: sustain pedal did not hold");
        rig.engine.pedal(0.0);
        let damped = rig.play(0.8);
        assert!(rms(&damped[damped.len() - 4800..]) < 0.005, "{source:?}: releasing pedal did not damp");

        // Swapping back to modeled retires the loaded model cleanly.
        rig.engine.set_loaded_model(None);
        rig.play(0.02);
        assert!(rig.engine.retired().is_some(), "{source:?}: expected retired model");
    }
}

#[test]
fn a_big_chord_is_held_under_full_scale_and_a_note_is_left_alone() {
    for kind in Kind::ALL {
        let mut rig = Rig::new(of(kind));
        rig.on(60, 1.0);
        let single = peak(&rig.play(1.0));
        assert!(single < 0.89, "{kind:?}: a single note ({single}) reaches the limiter");

        // Every key twice, struck as hard as can be, 12 dB up.
        let mut rig = Rig::new(Settings { level: 12.0, ..of(kind) });
        for (i, key) in (21..=108).chain(21..=108).enumerate() {
            rig.engine.note_on(Note { id: i as i32, port: 0, channel: (i / 88) as i16, key }, 1.0, |_| {});
        }
        let (left, right) = rig.stereo(1.0);
        let loudest = peak(&left).max(peak(&right));
        assert!(loudest < 1.0, "{kind:?}: {loudest}");
        assert!(rms(&left[43200..]) > 0.2, "{kind:?}: the chord is squashed to {}", rms(&left[43200..]));
    }
}

#[test]
fn key_on_mechanical_attack_transient_scales_with_noise_and_velocity() {
    for kind in Kind::ALL {
        let attack_peak = |noise, vel| {
            let mut rig = Rig::new(Settings { kind, noise, ..Settings::default() });
            rig.on(60, vel);
            rig.play(0.025)
        };
        let diff_soft: Vec<f32> = attack_peak(0.5, 0.35).iter().zip(attack_peak(0.0, 0.35)).map(|(a, b)| a - b).collect();
        let diff_hard: Vec<f32> = attack_peak(0.5, 0.95).iter().zip(attack_peak(0.0, 0.95)).map(|(a, b)| a - b).collect();
        let p_soft = peak(&diff_soft);
        let p_hard = peak(&diff_hard);
        assert!(p_soft > 0.001, "{kind:?}: key-on transient too quiet ({p_soft})");
        assert!(p_hard > 1.3 * p_soft, "{kind:?}: key-on transient should scale with velocity ({p_soft} -> {p_hard})");
    }
}

#[test]
fn player_perspective_stereo_spread_is_centered_at_middle_c_and_mono_clean() {
    for kind in Kind::ALL {
        // Middle C (60) is dead center when tremolo is off.
        let mut c4 = Rig::new(of(kind));
        c4.on(60, 0.7);
        let (l, r) = c4.stereo(0.15);
        assert_eq!(l, r, "{kind:?}: Middle C should be centered");

        // Bass (C2 = 36) pans gently left; treble (C6 = 84) pans gently right.
        let mut bass = Rig::new(of(kind));
        bass.on(36, 0.7);
        let (bl, br) = bass.stereo(0.15);
        assert!(rms(&bl) > rms(&br) * 1.15, "{kind:?}: bass should pan gently left");

        let mut treble = Rig::new(of(kind));
        treble.on(84, 0.7);
        let (tl, tr) = treble.stereo(0.15);
        assert!(rms(&tr) > rms(&tl) * 1.15, "{kind:?}: treble should pan gently right");
    }
}

#[test]
fn clavinet_has_24_mode_dual_pickup_harmonic_richness() {
    let mut rig = Rig::new(of(Kind::Clavinet));
    rig.on(40, 0.9); // E2 (~82.4 Hz): plenty of headroom below Nyquist for harmonics up to 24th.
    let x = &rig.play(0.25)[480..];
    let f0 = hz(40);
    // Upper harmonics (13..=20) should have real energy thanks to 24-mode string + dual-pickup comb.
    let upper: f64 = (13..=20).map(|h| partial(x, f64::from(h) * f0)).sum();
    let fund = partial(x, f0);
    assert!(upper > 0.05 * fund, "Clavinet E2 upper harmonics (13..=20) too weak: {upper} vs fund {fund}");
}

#[test]
fn clavinet_d6_pickup_rocker_eq_and_mute_bar_work() {
    use oscairn_ep_core::{ClavinetPickup, ClavinetRocker};

    // Pickup selector (CB, CA, DB, DA) produces distinct harmonic comb spectra.
    let render_pickup = |pickup| {
        let mut rig = Rig::new(Settings { clavinet_pickup: pickup, ..of(Kind::Clavinet) });
        rig.on(48, 0.85);
        rig.play(0.2)[480..].to_vec()
    };
    let cb = render_pickup(ClavinetPickup::Cb);
    let ca = render_pickup(ClavinetPickup::Ca);
    let db_p = render_pickup(ClavinetPickup::Db);
    let da = render_pickup(ClavinetPickup::Da);
    assert_ne!(cb, ca);
    assert_ne!(cb, db_p);
    assert_ne!(cb, da);
    assert_ne!(ca, da);

    // Mute bar shortens sustain dramatically compared to open strings.
    let mut open = Rig::new(of(Kind::Clavinet));
    open.on(48, 0.85);
    let open_audio = open.play(0.5);
    let mut muted = Rig::new(Settings { clavinet_mute: 0.9, ..of(Kind::Clavinet) });
    muted.on(48, 0.85);
    let muted_audio = muted.play(0.5);
    let open_tail = rms(&open_audio[14400..]);
    let muted_tail = rms(&muted_audio[14400..]);
    assert!(open_tail > 5.0 * muted_tail, "mute bar did not damp sustain: open={open_tail} muted={muted_tail}");

    // 4-band D6 rocker EQ: Soft darkens highs, Brilliant boosts highs, Medium boosts mids, Treble boosts upper-mids.
    let render_rocker = |rocker| {
        let mut rig = Rig::new(Settings { clavinet_rocker: rocker, ..of(Kind::Clavinet) });
        rig.on(60, 0.85);
        rig.play(0.25)[480..].to_vec()
    };
    let flat = render_rocker(ClavinetRocker::OFF);
    let soft = render_rocker(ClavinetRocker { soft: true, ..ClavinetRocker::OFF });
    let bril = render_rocker(ClavinetRocker { brilliant: true, ..ClavinetRocker::OFF });
    let med = render_rocker(ClavinetRocker { medium: true, ..ClavinetRocker::OFF });
    let treb = render_rocker(ClavinetRocker { treble: true, ..ClavinetRocker::OFF });
    let f0 = hz(60);
    let harm = |n: f64| n * f0 * (1.0 + 2.2e-4 * n * n).sqrt();
    assert!(partial(&bril, harm(16.0)) > 1.2 * partial(&flat, harm(16.0)), "Brilliant should boost highs");
    assert!(partial(&soft, harm(16.0)) < 0.85 * partial(&flat, harm(16.0)), "Soft should roll off highs");
    assert!(partial(&med, harm(3.0)) > 1.15 * partial(&flat, harm(3.0)), "Medium should boost mids");
    assert!(partial(&treb, harm(10.0)) > 1.15 * partial(&flat, harm(10.0)), "Treble should boost upper-mids");
}

#[test]
fn per_key_voicing_table_adjusts_tune_level_bell_and_bark_per_key() {
    use oscairn_ep_core::{KeyVoicing, LoadedModel, Model, SourceKind};

    let mut table = Box::new([KeyVoicing::NEUTRAL; 128]);
    // Key 60: +50 cents, +6 dB level, +6 dB bell, +6 dB bark. Key 62 stays neutral.
    table[60] = KeyVoicing { tune_cents: 50.0, level_db: 6.0, bell_db: 6.0, bark_db: 6.0 };

    let mut base = Rig::new(of(Kind::Tine));
    base.on(60, 0.6);
    let base_60 = base.play(0.3);

    let mut voiced = Rig::new(of(Kind::Tine));
    voiced.engine.set_loaded_model(Some(Box::new(LoadedModel {
        model: Model::built_in(Kind::Tine),
        source: SourceKind::Modeled,
        samples: None,
        voicing: Some(table),
    })));
    voiced.on(60, 0.6);
    let voiced_60 = voiced.play(0.3);

    // +6 dB level makes key 60 louder.
    assert!(rms(&voiced_60) > 1.5 * rms(&base_60));
    // +50 cents shifts fundamental above equal-temperament C4.
    let sharp_c4 = hz(60) * 2f64.powf(50.0 / 1200.0);
    assert!(partial(&voiced_60[2400..], sharp_c4) > 3.0 * partial(&voiced_60[2400..], hz(60)));

    // Untouched key 62 matches built-in exactly.
    let mut base_62 = Rig::new(of(Kind::Tine));
    base_62.on(62, 0.6);
    voiced.engine.reset();
    voiced.on(62, 0.6);
    assert_eq!(voiced.play(0.2), base_62.play(0.2));
}

#[test]
fn selectable_cabinet_and_tremolo_shapes_work() {
    use oscairn_ep_core::{Cabinet, CabinetCurve, LoadedModel, Model, SourceKind, TremoloShape};

    let render_cab = |cabinet: CabinetCurve| {
        let mut model = Model::built_in(Kind::Tine);
        model.cabinet = cabinet;
        let mut rig = Rig::new(of(Kind::Tine));
        rig.engine.set_loaded_model(Some(Box::new(LoadedModel { model, source: SourceKind::Modeled, samples: None, voicing: None })));
        rig.on(48, 0.8);
        rig.play(0.2)
    };
    let suitcase = render_cab(Cabinet::Suitcase4x10.curve());
    let twin = render_cab(Cabinet::Twin.curve());
    let direct = render_cab(Cabinet::Direct.curve());
    assert_ne!(suitcase, twin);
    assert_ne!(suitcase, direct);
    assert_ne!(twin, direct);

    // Settings cabinet override: `Some(Cabinet::Direct)` matches `CabinetCurve::DIRECT` to the bit.
    let mut direct_override = Rig::new(Settings { cabinet: Some(Cabinet::Direct), ..of(Kind::Tine) });
    direct_override.on(48, 0.8);
    assert_eq!(direct_override.play(0.2), direct);

    // Settings cabinet override: `Some(Cabinet::Twin)` matches Twin model curve to the bit.
    let mut twin_override = Rig::new(Settings { cabinet: Some(Cabinet::Twin), ..of(Kind::Tine) });
    twin_override.on(48, 0.8);
    assert_eq!(twin_override.play(0.2), twin);

    // Custom numeric CabinetCurve produces distinct, finite voicing.
    let custom = CabinetCurve {
        enabled: true,
        hp_hz: 120.0,
        lp_hz: 3200.0,
        body_hz: 180.0,
        body_gain: 0.4,
        mid_lo_hz: 400.0,
        mid_hi_hz: 1200.0,
        mid_gain: 0.5,
        pres_lo_hz: 1800.0,
        pres_hi_hz: 4200.0,
        pres_gain: -0.2,
    };
    let custom_out = render_cab(custom);
    assert_ne!(custom_out, suitcase);
    assert_ne!(custom_out, direct);

    // Settings tremolo_shape override switches waveform cleanly.
    let render_trem = |shape: Option<TremoloShape>| {
        let mut rig = Rig::new(Settings { tremolo_depth: 0.9, tremolo_rate: 5.0, tremolo_stereo: false, tremolo_shape: shape, ..of(Kind::Tine) });
        rig.on(60, 0.7);
        rig.play(0.3)
    };
    assert_ne!(render_trem(Some(TremoloShape::Square)), render_trem(Some(TremoloShape::Sine)));

    // All 5 tremolo shapes produce smooth finite modulation and honor model stereo override.
    for shape in [TremoloShape::OpticalSuitcase, TremoloShape::OpticalReed, TremoloShape::Sine, TremoloShape::Triangle, TremoloShape::Square] {
        let mut model = Model::built_in(Kind::Tine);
        model.tremolo_shape = shape;
        model.tremolo_stereo = Some(false);
        let mut rig = Rig::new(Settings { tremolo_depth: 0.9, tremolo_rate: 5.0, tremolo_stereo: true, ..of(Kind::Tine) });
        rig.engine.set_loaded_model(Some(Box::new(LoadedModel { model, source: SourceKind::Modeled, samples: None, voicing: None })));
        rig.on(60, 0.7);
        let (l, r) = rig.stereo(0.5);
        assert_eq!(l, r, "{shape:?}: model tremolo_stereo=false should force mono tremolo");
        let chunks: Vec<f32> = l[4800..].chunks(960).map(rms).collect();
        let ratio = chunks.iter().fold(0.0f32, |m, x| m.max(*x)) / chunks.iter().fold(9.0f32, |m, x| m.min(*x));
        assert!(ratio > 2.5, "{shape:?}: tremolo depth too weak ({ratio})");
    }
}

#[test]
fn streamed_playback_is_bit_exact_with_ram_and_underrun_fades_cleanly() {
    use oscairn_ep_core::{LoadedModel, Model, SampleBank, SampleRegion, SourceKind};
    use oscairn_sample_playback::stream::{streams, IoState, Source, StreamsIo, STREAMS};
    use oscairn_sample_playback::view::{GUARD_POST, GUARD_PRE, OVERREAD};
    use oscairn_sample_playback::SampleView;
    use std::sync::Arc;

    struct MemSource {
        pcm: Vec<i16>,
        channels: usize,
        head: usize,
    }

    let pump = |io: &mut StreamsIo, written: &mut [usize; STREAMS]| {
        for (k, w) in written.iter_mut().enumerate() {
            match io.poll(k) {
                IoState::Free => {
                    *w = 0;
                    continue;
                }
                IoState::Started => *w = 0,
                IoState::Active => {}
            }
            let Some(src) = io.source::<MemSource>(k) else { continue };
            let (pcm, c, head) = (src.pcm.clone(), src.channels, src.head);
            let total_frames = pcm.len() / c;
            let tail_frames = total_frames.saturating_sub(head) + GUARD_POST as usize;
            while *w < tail_frames {
                let (room, _) = io.room(k);
                let unit = 512.min(tail_frames - *w);
                if room < unit {
                    break;
                }
                let start = head + *w;
                io.write(k, unit, |f, ch| {
                    let frame = start + f;
                    if frame < total_frames {
                        pcm[frame * c + ch]
                    } else {
                        0
                    }
                });
                *w += unit;
                if *w >= tail_frames {
                    io.finish(k);
                }
            }
        }
    };

    let region = SampleRegion {
        key_lo: 0,
        key_hi: 127,
        vel_lo: 1,
        vel_hi: 127,
        root: 69,
        transpose: 0,
        tune_cents: 0.0,
        gain: 1.0,
        start: 0,
        end: 0,
        loop_start: 0,
        loop_end: 0,
        looped: false,
        sample: 0,
    };

    // 1. Bit-exact RAM vs streamed equivalence (both mono and stereo, well past the preload head).
    for channels in [1usize, 2usize] {
        let frames = 32_000usize;
        let head = 4_096usize;
        let mut pcm = Vec::with_capacity(frames * channels);
        for i in 0..frames {
            let t = i as f64 / f64::from(RATE);
            let env = (-t * 1.5).exp();
            let l = (env * (TAU * 440.0 * t).sin() * 26_000.0) as i16;
            pcm.push(l);
            if channels == 2 {
                let r = (env * (TAU * 440.0 * t + 0.3).sin() * 24_000.0) as i16;
                pcm.push(r);
            }
        }

        let ram_view = SampleView::whole(&pcm, channels as u8, RATE).unwrap();
        let mut head_buf = vec![0i16; (GUARD_PRE as usize + head + OVERREAD as usize) * channels];
        head_buf[GUARD_PRE as usize * channels..][..head * channels].copy_from_slice(&pcm[..head * channels]);
        let src: Source = Arc::new(MemSource { pcm: pcm.clone(), channels, head });
        let stream_view = SampleView::new(Arc::new(head_buf), frames as u32, head as u32, channels as u8, RATE).unwrap().with_stream(src);
        stream_view.check().unwrap();

        let render_with = |view: SampleView, do_pump: bool| {
            let (pool, mut io) = streams(None);
            let mut written = [0usize; STREAMS];
            let mut engine = Engine::new(RATE, of(Kind::Tine));
            engine.set_streams(Some(Box::new(pool)));
            let bank = SampleBank { samples: vec![view], regions: vec![region], level: 1.0 };
            engine.set_loaded_model(Some(Box::new(LoadedModel {
                model: Model::built_in(Kind::Tine),
                source: SourceKind::Sampled,
                samples: Some(bank),
                voicing: None,
            })));
            engine.note_on(note(69), 0.9, |_| ());
            let mut woke = engine.take_stream_wake();
            if do_pump {
                pump(&mut io, &mut written);
            }
            let total = 24_000usize;
            let (mut left, mut right) = (vec![0.0f32; total], vec![0.0f32; total]);
            for (l, r) in left.chunks_mut(128).zip(right.chunks_mut(128)) {
                engine.render(l, r, |_| ());
                woke |= engine.take_stream_wake();
                if do_pump {
                    pump(&mut io, &mut written);
                }
            }
            (left, right, woke)
        };

        let (ram_l, ram_r, ram_woke) = render_with(ram_view, false);
        let (str_l, str_r, str_woke) = render_with(stream_view, true);
        assert!(!ram_woke, "ch={channels}: RAM-resident view must never wake streamer");
        assert!(str_woke, "ch={channels}: streamed view must wake streamer");
        assert_eq!(ram_l, str_l, "ch={channels}: streamed left channel must be bit-exact with RAM");
        assert_eq!(ram_r, str_r, "ch={channels}: streamed right channel must be bit-exact with RAM");
        assert!(rms(&str_l[10_000..]) > 0.01, "ch={channels}: streamed sustain tail must be audible");
    }

    // 2. Underrun (stalled I/O): voice fades out cleanly without clicks and returns its ring to Free.
    let frames = 32_000usize;
    let head = 4_096usize;
    let pcm: Vec<i16> = (0..frames).map(|i| ((TAU * 220.0 * i as f64 / f64::from(RATE)).sin() * 24_000.0) as i16).collect();
    let mut head_buf = vec![0i16; GUARD_PRE as usize + head + OVERREAD as usize];
    head_buf[GUARD_PRE as usize..][..head].copy_from_slice(&pcm[..head]);
    let src: Source = Arc::new(MemSource { pcm, channels: 1, head });
    let stream_view = SampleView::new(Arc::new(head_buf), frames as u32, head as u32, 1, RATE).unwrap().with_stream(src);

    let (pool, mut io) = streams(None);
    let mut engine = Engine::new(RATE, of(Kind::Tine));
    engine.set_streams(Some(Box::new(pool)));
    engine.set_loaded_model(Some(Box::new(LoadedModel {
        model: Model::built_in(Kind::Tine),
        source: SourceKind::Sampled,
        samples: Some(SampleBank { samples: vec![stream_view], regions: vec![region], level: 1.0 }),
        voicing: None,
    })));
    let mut ended = Vec::new();
    engine.note_on(note(69), 0.9, |n| ended.push(n.id));
    assert!(engine.take_stream_wake());
    // Never write any frames to `io` — simulate a completely stalled disk thread.
    let mut out_l = vec![0.0f32; 16_000];
    let mut out_r = vec![0.0f32; 16_000];
    for (l, r) in out_l.chunks_mut(128).zip(out_r.chunks_mut(128)) {
        engine.render(l, r, |n| ended.push(n.id));
    }
    assert!(out_l.iter().all(|x| x.is_finite() && !x.is_subnormal()));
    assert_eq!(ended, [69], "underrun voice must end cleanly");
    assert_eq!(engine.sounding(), 0, "underrun voice must be freed");
    assert!(rms(&out_l[12_000..]) < 1e-5, "output must be silent after underrun fade");
    // Poll all rings and verify the released ring returns to Free.
    for k in 0..STREAMS {
        assert!(matches!(io.poll(k), IoState::Free));
    }
}

#[test]
fn render_handles_zero_one_large_and_mismatched_buffer_lengths() {
    let mut engine = Engine::new(RATE, Settings::default());
    engine.note_on(note(60), 0.8, |_| {});

    // Zero-length block.
    engine.render(&mut [], &mut [], |_| {});

    // 1-sample blocks.
    for _ in 0..32 {
        let (mut l, mut r) = ([0.0; 1], [0.0; 1]);
        engine.render(&mut l, &mut r, |_| {});
        assert!(l[0].is_finite() && r[0].is_finite());
    }

    // Mismatched L/R buffer lengths must never panic and must zero excess tail.
    let mut l = vec![1.0; 100];
    let mut r = vec![1.0; 25];
    engine.render(&mut l, &mut r, |_| {});
    assert!(l.iter().chain(&r).all(|x| x.is_finite()));
    assert!(l[25..].iter().all(|x| *x == 0.0));

    let mut l = vec![1.0; 17];
    let mut r = vec![1.0; 80];
    engine.render(&mut l, &mut r, |_| {});
    assert!(l.iter().chain(&r).all(|x| x.is_finite()));
    assert!(r[17..].iter().all(|x| *x == 0.0));

    // Large block (4096).
    let (mut l, mut r) = (vec![0.0; 4096], vec![0.0; 4096]);
    engine.render(&mut l, &mut r, |_| {});
    assert!(l.iter().chain(&r).all(|x| x.is_finite()));
}

#[test]
fn extreme_sample_rates_and_high_keys_stay_finite_and_bounded() {
    for rate in [8_000.0f32, 44_100.0, 48_000.0, 96_000.0, 192_000.0, 384_000.0] {
        for kind in Kind::ALL {
            let s = Settings { kind, drive: 1.0, bass: 15.0, treble: 15.0, tremolo_depth: 1.0, tremolo_rate: 12.0, ..Settings::default() };
            let mut engine = Engine::new(rate, s);
            for key in [21i16, 60, 105, 108, 114, 127] {
                engine.note_on(note(key), 1.0, |_| {});
            }
            let (mut l, mut r) = (vec![0.0; 256], vec![0.0; 256]);
            for _ in 0..8 {
                engine.render(&mut l, &mut r, |_| {});
                assert!(l.iter().chain(&r).all(|x| x.is_finite() && x.abs() <= 1.0), "unstable output at {rate} Hz ({kind:?})");
            }
        }
    }
}

#[test]
fn non_finite_inputs_do_not_poison_engine_state() {
    let mut engine = Engine::new(RATE, Settings::default());
    engine.pedal(f32::NAN);
    engine.pedal(f32::INFINITY);
    engine.pitch_bend(f32::NAN);
    engine.note_on(note(60), f32::NAN, |_| {});
    engine.set_note_tuning(note(60), f32::NAN);
    engine.set_note_volume(note(60), f32::NAN);
    engine.set_note_volume(note(60), f32::INFINITY);
    let (mut l, mut r) = (vec![0.0; 256], vec![0.0; 256]);
    engine.render(&mut l, &mut r, |_| {});
    assert!(l.iter().chain(&r).all(|x| x.is_finite()), "NaN/Inf leaked into audio output");
    engine.note_off(note(60), f32::NAN);
    engine.pedal(0.0);
    for _ in 0..2000 {
        engine.render(&mut l, &mut r, |_| {});
        assert!(l.iter().chain(&r).all(|x| x.is_finite()));
        if engine.quiet() {
            break;
        }
    }
    assert!(engine.quiet(), "engine failed to return to quiet after non-finite inputs");
}

#[test]
fn pending_model_swap_completes_across_reset_and_quiet_render() {
    use oscairn_ep_core::{LoadedModel, Model, SampleBank, SampleRegion, SourceKind};
    use oscairn_sample_playback::SampleView;
    use std::f64::consts::TAU;

    let make_model = |freq: f64| -> Box<LoadedModel> {
        let pcm: Vec<i16> = (0..24_000).map(|i| ((TAU * freq * i as f64 / f64::from(RATE)).sin() * 24_000.0) as i16).collect();
        let view = SampleView::whole(&pcm, 1, RATE).unwrap();
        let region = SampleRegion {
            key_lo: 0,
            key_hi: 127,
            vel_lo: 1,
            vel_hi: 127,
            root: 69,
            transpose: 0,
            tune_cents: 0.0,
            gain: 1.0,
            start: 0,
            end: 0,
            loop_start: 0,
            loop_end: 0,
            looped: false,
            sample: 0,
        };
        let bank = SampleBank { samples: vec![view], regions: vec![region], level: 1.0 };
        Box::new(LoadedModel { model: Model::built_in(Kind::Tine), source: SourceKind::Sampled, samples: Some(bank), voicing: None })
    };

    let mut rig = Rig::new(of(Kind::Tine));
    rig.engine.set_loaded_model(Some(make_model(440.0)));
    rig.on(69, 0.8);
    rig.play(0.05);

    // Request swap to 880 Hz while 440 Hz sampled voice is active, then reset immediately.
    rig.engine.set_loaded_model(Some(make_model(880.0)));
    assert!(rig.engine.is_changing());
    rig.engine.reset();
    rig.play(0.02);

    assert!(!rig.engine.is_changing(), "pending model swap must complete after reset");
    assert!(rig.engine.retired().is_some(), "previous model must be retired after reset");

    // Next note must play the new 880 Hz model, not the old 440 Hz one.
    rig.on(69, 0.8);
    let y = rig.play(0.2);
    let tail = &y[2400..];
    assert!(partial(tail, 880.0) > 5.0 * partial(tail, 440.0), "expected 880 Hz after model swap + reset");
}
