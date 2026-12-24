// SPDX-License-Identifier: AGPL-3.0-or-later
//! The engine's cost a block and its loudest sample on chords: `cargo run --release -p oscairn-ep-core --example bench`.
//!
//! 48 kHz, 128-frame blocks, every note held at velocity 0.85. Beyond 88 keys a note repeats on the next channel.

use oscairn_ep_core::{Engine, Kind, Note, Settings};
use std::time::Instant;

const RATE: f32 = 48000.0;
const BLOCK: usize = 128;

/// The `i`th of a spread of notes from key 28 up, on as many channels as it takes.
fn spread(i: usize) -> Note {
    let key = 28 + (i * 37 % 72) as i16;
    Note { id: i as i32, port: 0, channel: (i / 72) as i16, key }
}

fn engine(kind: Kind, notes: impl IntoIterator<Item = Note>) -> Engine {
    let mut e = Engine::new(RATE, Settings { kind, ..Settings::default() });
    for n in notes {
        e.note_on(n, 0.85, |_| {});
    }
    e
}

fn render(e: &mut Engine, blocks: usize, peak: &mut f32) {
    let (mut l, mut r) = ([0.0f32; BLOCK], [0.0f32; BLOCK]);
    for _ in 0..blocks {
        e.render(&mut l, &mut r, |_| {});
        *peak = l.iter().chain(&r).fold(*peak, |m, x| m.max(x.abs()));
    }
}

/// µs a block over one second of sound after the first 50 ms, the best of three.
fn cost(kind: Kind, voices: usize) -> f64 {
    let blocks = RATE as usize / BLOCK;
    (0..3)
        .map(|_| {
            let mut e = engine(kind, (0..voices).map(spread));
            render(&mut e, 20, &mut 0.0);
            assert_eq!(e.sounding(), voices);
            let t = Instant::now();
            render(&mut e, blocks, &mut 0.0);
            t.elapsed().as_secs_f64() * 1e6 / blocks as f64
        })
        .fold(f64::INFINITY, f64::min)
}

/// The loudest sample in dBFS over the first second.
fn peak_db(kind: Kind, notes: &[Note]) -> f64 {
    let mut e = engine(kind, notes.iter().copied());
    let mut peak = 0.0;
    render(&mut e, RATE as usize / BLOCK, &mut peak);
    20.0 * f64::from(peak).log10()
}

fn main() {
    let at = |key: i16, channel: i16| Note { id: i32::from(key) + 128 * i32::from(channel), port: 0, channel, key };
    // Middle C; C major across an octave; then C, E and G over the keyboard, doubled on more channels to reach 64.
    let triad: Vec<i16> = (28..=100).filter(|k| [0, 4, 7].contains(&(k % 12))).collect();
    let chords: [(&str, Vec<Note>); 4] = [
        ("1 note", vec![at(60, 0)]),
        ("4-note chord", [60, 64, 67, 72].map(|k| at(k, 0)).to_vec()),
        ("16-voice chord", triad.iter().take(16).map(|&k| at(k, 0)).collect()),
        ("64-voice chord", (0..64).map(|i| at(triad[i % triad.len()], (i / triad.len()) as i16)).collect()),
    ];
    println!("| Type | 0 | 32 | 64 | 128 | 256 |\n|---|---|---|---|---|---|");
    for kind in Kind::ALL {
        let row: Vec<String> = [0, 32, 64, 128, 256].iter().map(|&v| format!("{:.1}", cost(kind, v))).collect();
        println!("| {kind:?} | {} |", row.join(" | "));
    }
    println!("\n| Type | {} |\n|---|---|---|---|---|", chords.iter().map(|c| c.0).collect::<Vec<_>>().join(" | "));
    for kind in Kind::ALL {
        let row: Vec<String> = chords.iter().map(|(_, n)| format!("{:+.1}", peak_db(kind, n))).collect();
        println!("| {kind:?} | {} |", row.join(" | "));
    }
}
