// SPDX-License-Identifier: AGPL-3.0-or-later
//! Release-mode streaming benchmark and high-polyphony stress test.
//!
//! Run with:
//! `CARGO_BUILD_JOBS=3 cargo test --locked --release -p oscairn-ep --test streaming_bench -- --ignored --nocapture`

use oscairn_ep::item::{self, SampleResolver};
use oscairn_ep::DEFAULT_STREAM_RINGS;
use oscairn_ep_core::{Engine, Kind, Note, Settings};
use oscairn_sample_io::{stream_ring_cap, Found, Streamer};
use oscairn_sample_playback::stream::pool_bytes_for;
use samplepack::flac;
use samplepack::pack::{self, IndexEntry, RecordParams, VerifyScratch, PAGE};
use samplepack::waveform::{self, KeyBank};
use serde_json::json;
use std::path::Path;
use std::time::{Duration, Instant};

struct NoHostResolver;
impl SampleResolver for NoHostResolver {
    fn resolve_waveform(&self, _: &str) -> Option<std::path::PathBuf> {
        None
    }
    fn resolve_sample(&self, _: &str, _: &[u8; 32]) -> Result<Option<Found>, String> {
        Ok(None)
    }
}

/// Encodes mono 48 kHz 16-bit PCM into verbatim 1024-sample FLAC blocks for `.osp` benchmark fixtures.
fn encode_verbatim_flac_1024(pcm: &[i16]) -> (Vec<u8>, Vec<u32>) {
    let mut data = Vec::with_capacity(pcm.len() * 2 + (pcm.len() / 1024 + 1) * 16);
    let mut table = Vec::with_capacity(pcm.len() / 1024 + 2);
    table.push(0u32);
    for (idx, chunk) in pcm.chunks(1024).enumerate() {
        // Sync 0xFFF8, block_size code 10 (1024) | sample_rate code 10 (48 kHz), channels=0 (mono) | bps=4 (16-bit).
        let mut frame = Vec::with_capacity(16 + chunk.len() * 2);
        frame.extend_from_slice(&[0xFF, 0xF8, (10 << 4) | 10, 4 << 1]);
        let mut num = [0u8; 7];
        let nlen = flac::coded_number(idx as u32, &mut num);
        frame.extend_from_slice(&num[..nlen]);
        frame.push(flac::crc8(&frame));
        frame.push(0x02); // verbatim subframe
        for &s in chunk {
            frame.extend_from_slice(&s.to_be_bytes());
        }
        let crc = flac::crc16(&frame);
        frame.extend_from_slice(&crc.to_be_bytes());
        data.extend_from_slice(&frame);
        table.push(data.len() as u32);
    }
    (data, table)
}

fn write_pack(path: &Path, samples: &[Vec<i16>]) -> Vec<[u8; 32]> {
    let mut file = vec![0u8; PAGE];
    pack::write_pack_header(&mut file).unwrap();
    let mut vs = VerifyScratch::new();
    let mut entries = Vec::with_capacity(samples.len());
    let mut ids = Vec::with_capacity(samples.len());
    for pcm in samples {
        let (frame_data, table) = encode_verbatim_flac_1024(pcm);
        let p = RecordParams {
            channels: 1,
            rate: 48_000,
            block_size: 1024,
            frames: pcm.len() as u32,
            window: 0,
            credit: "streaming bench",
            frame_data: &frame_data,
            table: &table,
        };
        let len = pack::record_len(&p).unwrap();
        let offset = file.len() as u64;
        let mut rec = vec![0u8; len];
        let info = pack::write_record(&p, &mut vs, &mut rec).unwrap();
        file.extend_from_slice(&rec);
        entries.push(IndexEntry { id: info.id, offset, length: len as u64, preload: u64::from(info.head_len) + u64::from(info.window_bytes) });
        ids.push(info.id);
    }
    let tlen = pack::trailer_len(entries.len()).unwrap();
    let toff = file.len() as u64;
    let mut trailer = vec![0u8; tlen];
    pack::write_trailer(&entries, toff, &mut trailer).unwrap();
    file.extend_from_slice(&trailer);
    std::fs::write(path, &file).unwrap();
    ids
}

fn build_64mib_ep_bank(dir: &Path) -> (std::path::PathBuf, String) {
    // 64 MiB decoded 16-bit PCM = 32 samples x 1,048,576 frames (~21.85 s each at 48 kHz = 2 MiB each).
    let num_samples = 32usize;
    let frames_per_sample = 1_048_576usize;
    let mut pcms = Vec::with_capacity(num_samples);
    for s in 0..num_samples {
        let hz = 65.41 * 2.0f64.powf(s as f64 * 2.0 / 12.0);
        let mut pcm = Vec::with_capacity(frames_per_sample);
        for i in 0..frames_per_sample {
            let t = i as f64 / 48_000.0;
            let env = (-t * 0.35).exp();
            pcm.push((env * (std::f64::consts::TAU * hz * t).sin() * 22_000.0) as i16);
        }
        pcms.push(pcm);
    }
    let ids = write_pack(&dir.join("ep64.osp"), &pcms);
    let banks: Vec<KeyBank> = (0..num_samples)
        .map(|s| {
            let lo = (21 + s * 2).min(108) as u8;
            let hi = if s + 1 == num_samples { 108 } else { (22 + s * 2).min(108) as u8 };
            KeyBank { key_lo: lo, key_hi: hi, vel_lo: 1, vel_hi: 127, root: lo, sample: s as u16, ..Default::default() }
        })
        .collect();
    let wf_len = waveform::file_len(&banks, &ids).unwrap();
    let mut wf_buf = vec![0u8; wf_len];
    waveform::build(&banks, &ids, &mut wf_buf).unwrap();
    std::fs::write(dir.join("ep64.owf"), &wf_buf).unwrap();

    let model_id = "com.example.ep.bench64".to_owned();
    let doc_path = dir.join("ep64.json");
    let doc = json!({
        "format": item::TYPE,
        "version": 1,
        "info": { "id": model_id, "name": "Bench 64 MiB", "fits": { "type": 0 } },
        "source": "sampled",
        "notes": { "waveform": "ep64.owf", "level": 1.0 }
    });
    std::fs::write(&doc_path, doc.to_string()).unwrap();
    (doc_path, model_id)
}

fn build_short_hybrid_bank(dir: &Path) -> (std::path::PathBuf, String) {
    // 32 short onset samples (4,096 frames = 85.3 ms <= 250 ms preload) -> 256 KiB total, 100% RAM-resident.
    let num_samples = 32usize;
    let frames_per_sample = 4_096usize;
    let mut pcms = Vec::with_capacity(num_samples);
    for s in 0..num_samples {
        let hz = 130.81 * 2.0f64.powf(s as f64 * 2.0 / 12.0);
        let mut pcm = Vec::with_capacity(frames_per_sample);
        for i in 0..frames_per_sample {
            let t = i as f64 / 48_000.0;
            let env = (-t * 25.0).exp();
            pcm.push((env * (std::f64::consts::TAU * hz * t).sin() * 20_000.0) as i16);
        }
        pcms.push(pcm);
    }
    let ids = write_pack(&dir.join("hybrid_onset.osp"), &pcms);
    let banks: Vec<KeyBank> = (0..num_samples)
        .map(|s| {
            let lo = (21 + s * 2).min(108) as u8;
            let hi = if s + 1 == num_samples { 108 } else { (22 + s * 2).min(108) as u8 };
            KeyBank { key_lo: lo, key_hi: hi, vel_lo: 1, vel_hi: 127, root: lo, sample: s as u16, ..Default::default() }
        })
        .collect();
    let wf_len = waveform::file_len(&banks, &ids).unwrap();
    let mut wf_buf = vec![0u8; wf_len];
    waveform::build(&banks, &ids, &mut wf_buf).unwrap();
    std::fs::write(dir.join("hybrid_onset.owf"), &wf_buf).unwrap();

    let model_id = "com.example.ep.bench_hybrid".to_owned();
    let doc_path = dir.join("hybrid_onset.json");
    let doc = json!({
        "format": item::TYPE,
        "version": 1,
        "info": { "id": model_id, "name": "Bench Hybrid Onset", "fits": { "type": 0 } },
        "source": "hybrid",
        "notes": { "waveform": "hybrid_onset.owf", "level": 1.0 }
    });
    std::fs::write(&doc_path, doc.to_string()).unwrap();
    (doc_path, model_id)
}

#[test]
#[ignore = "release-mode streaming benchmark; run with --release -- --ignored --nocapture"]
fn benchmark_per_sample_streaming_and_high_polyphony() {
    let dir = std::env::temp_dir().join(format!("oscairn-ep-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let (doc64, id64) = build_64mib_ep_bank(&dir);
    let (doc_hyb, id_hyb) = build_short_hybrid_bank(&dir);
    let osp64_bytes = std::fs::metadata(dir.join("ep64.osp")).unwrap().len();
    let osp_hyb_bytes = std::fs::metadata(dir.join("hybrid_onset.osp")).unwrap().len();

    // 1. Load time & RAM footprint: 64 MiB EP bank (whole-RAM vs per-sample streaming) + short hybrid onset bank.
    let mut whole_times_ms = Vec::new();
    let mut whole_ram = 0u64;
    for _ in 0..3 {
        let t0 = Instant::now();
        let (m, _) = item::load_whole(&doc64, &id64, &NoHostResolver).unwrap();
        whole_times_ms.push(t0.elapsed().as_secs_f64() * 1e3);
        whole_ram = m.samples.as_ref().unwrap().bytes();
        assert!(!m.streams());
    }
    whole_times_ms.sort_by(f64::total_cmp);

    let mut stream_times_ms = Vec::new();
    let mut stream_ram = 0u64;
    let mut streamed_model = None;
    for _ in 0..3 {
        let t0 = Instant::now();
        let (m, _) = item::load(&doc64, &id64, &NoHostResolver).unwrap();
        stream_times_ms.push(t0.elapsed().as_secs_f64() * 1e3);
        stream_ram = m.samples.as_ref().unwrap().bytes();
        assert!(m.streams());
        streamed_model = Some(m);
    }
    stream_times_ms.sort_by(f64::total_cmp);
    let streamed_model = streamed_model.unwrap();

    let mut hyb_times_ms = Vec::new();
    let mut hyb_ram = 0u64;
    for _ in 0..3 {
        let t0 = Instant::now();
        let (m, _) = item::load(&doc_hyb, &id_hyb, &NoHostResolver).unwrap();
        hyb_times_ms.push(t0.elapsed().as_secs_f64() * 1e3);
        hyb_ram = m.samples.as_ref().unwrap().bytes();
        assert!(!m.streams(), "short hybrid onset bank must stay 100% RAM-resident");
    }
    hyb_times_ms.sort_by(f64::total_cmp);

    println!("=== LOAD TIME & RAM FOOTPRINT ===");
    println!(
        "64 MiB EP bank (.osp on disk: {:.2} MiB): whole-RAM median={:.2} ms, RAM={:.2} MiB",
        osp64_bytes as f64 / (1024.0 * 1024.0),
        whole_times_ms[1],
        whole_ram as f64 / (1024.0 * 1024.0),
    );
    let rings = stream_ring_cap(DEFAULT_STREAM_RINGS);
    println!(
        "64 MiB EP bank (per-sample stream):       stream    median={:.2} ms, RAM={:.2} MiB (+ {:.2} MiB ring pool for {} rings)",
        stream_times_ms[1],
        stream_ram as f64 / (1024.0 * 1024.0),
        pool_bytes_for(rings) as f64 / (1024.0 * 1024.0),
        rings,
    );
    println!(
        "Short hybrid onset bank (.osp: {:.1} KiB): median={:.2} ms, RAM={:.2} KiB, streams=false (0 Streamer)",
        osp_hyb_bytes as f64 / 1024.0,
        hyb_times_ms[1],
        hyb_ram as f64 / 1024.0,
    );

    // 2 & 3. Real-time audio-thread CPU (mean & p99 us / 128-frame block at 48 kHz) & high-polyphony stress test
    //        (sustain pedal down + 32 and 64 simultaneous streaming voices, real-time mode, offline=false).
    println!("=== REAL-TIME AUDIO-THREAD CPU & HIGH-POLYPHONY STREAMING STRESS ===");
    for poly in [32usize, 64usize] {
        let (streamer, streams) = Streamer::with_capacity(rings).unwrap();
        // Real-time mode (NOT offline): audio thread never waits on disk I/O!
        streams.offline_switch().set(false);
        let mut engine = Engine::new(48_000.0, Settings { kind: Kind::Tine, noise: 0.0, polyphony: poly, ..Settings::default() });
        engine.set_streams(Some(Box::new(streams)));
        engine.set_loaded_model(Some(Box::new(streamed_model.clone())));
        engine.pedal(1.0);

        for i in 0..poly {
            let key = 24 + i as i16;
            engine.note_on(Note { id: i as i32 + 1, port: 0, channel: 0, key }, 0.75, |_| ());
            engine.note_off(Note { id: i as i32 + 1, port: 0, channel: 0, key }, 0.5);
        }
        if engine.take_stream_wake() {
            streamer.wake();
        }
        let peak_rings = engine.streaming_voices();

        // Render 2.0 seconds (750 blocks of 128 frames at 48 kHz, 2667 us/block budget) paced at real-time
        // so the disk thread runs under realistic real-time deadlines past the 250 ms preload window!
        let blocks = 750usize;
        let block_period = Duration::from_secs_f64(128.0 / 48_000.0);
        let mut block_us = Vec::with_capacity(blocks);
        let mut ended = 0usize;
        let mut max_step_jump = 0.0f32;
        let mut prev_l = 0.0f32;
        let mut l = [0.0f32; 128];
        let mut r = [0.0f32; 128];

        let start_wall = Instant::now();
        for blk in 0..blocks {
            let t0 = Instant::now();
            engine.render(&mut l, &mut r, |_| ended += 1);
            if engine.take_stream_wake() {
                streamer.wake();
            }
            block_us.push(t0.elapsed().as_secs_f64() * 1e6);

            // Check for clicks/discontinuities past the initial attack transient (blocks >= 100, i.e. > 266 ms).
            if blk >= 100 {
                for &s in &l {
                    let jump = (s - prev_l).abs();
                    if jump > max_step_jump {
                        max_step_jump = jump;
                    }
                    prev_l = s;
                }
            } else {
                prev_l = l[127];
            }

            let target = start_wall + block_period * (blk as u32 + 1);
            if let Some(rem) = target.checked_duration_since(Instant::now()) {
                if rem > Duration::from_micros(200) {
                    std::thread::sleep(rem - Duration::from_micros(150));
                }
            }
        }

        let underruns = engine.stream_underruns();
        let active_end = engine.streaming_voices();
        block_us.sort_by(f64::total_cmp);
        let mean_us = block_us.iter().sum::<f64>() / block_us.len() as f64;
        let p50_us = block_us[block_us.len() / 2];
        let p99_us = block_us[(block_us.len() * 99) / 100];
        let max_us = *block_us.last().unwrap();

        println!(
            "{poly:2} voices (2.0 s @ 48 kHz, 128f/blk = 2667 us budget): mean={mean_us:.1} us, p50={p50_us:.1} us, p99={p99_us:.1} us, max={max_us:.1} us | rings={peak_rings}/{rings} (end={active_end}), underruns={underruns}, dropped={ended}, max_sustain_delta={max_step_jump:.4}"
        );
        assert_eq!(underruns, 0, "{poly}-voice real-time streaming had underruns!");
        assert_eq!(ended, 0, "{poly}-voice sustain dropped voices prematurely!");
        assert_eq!(active_end, poly, "all {poly} voices must remain actively streaming");
    }

    let _ = std::fs::remove_dir_all(&dir);
}
