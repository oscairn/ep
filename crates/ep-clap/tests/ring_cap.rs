// SPDX-License-Identifier: AGPL-3.0-or-later
//! Integration tests for configurable streaming ring pool capacity (`stream_ring_cap(64)`),
//! `OSCAIRN_MAX_STREAM_RINGS` capping, `oscairn.memory` reporting, clean ring-aware voice stealing,
//! and zero audio-thread allocations (`no_alloc`).

use oscairn_ep::item::{self, SampleResolver};
use oscairn_ep::{clap_entry, DEFAULT_STREAM_RINGS, PICKER};
use oscairn_ep_core::{Engine, Kind, Note, Settings};
use oscairn_plugin::clap_sys::audio_buffer::clap_audio_buffer;
use oscairn_plugin::clap_sys::events::{clap_event_header, clap_event_note, clap_input_events, clap_output_events, CLAP_EVENT_NOTE_OFF, CLAP_EVENT_NOTE_ON};
use oscairn_plugin::clap_sys::factory::plugin_factory::{clap_plugin_factory, CLAP_PLUGIN_FACTORY_ID};
use oscairn_plugin::clap_sys::host::clap_host;
use oscairn_plugin::clap_sys::plugin::clap_plugin;
use oscairn_plugin::clap_sys::process::clap_process;
use oscairn_plugin::clap_sys::version::CLAP_VERSION;
use oscairn_plugin::sys;
use oscairn_sample_io::{stream_ring_cap, Found, Streamer};
use oscairn_sample_playback::stream::{pool_bytes_for, POOL_BYTES};
use samplepack::flac;
use samplepack::pack::{self, IndexEntry, RecordParams, VerifyScratch, PAGE};
use samplepack::waveform::{self, KeyBank};
use serde_json::json;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock};

struct Counting;

thread_local! {
    static CALLS: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: forwards to `System` while counting allocations/deallocations on this thread.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        CALLS.set(CALLS.get() + 1);
        // SAFETY: forwarded to System.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        CALLS.set(CALLS.get() + 1);
        // SAFETY: forwarded to System.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// Serializes tests that mutate `OSCAIRN_MAX_STREAM_RINGS` in this test binary.
static ENV_LOCK: Mutex<()> = Mutex::new(());

struct NoHostResolver;

impl SampleResolver for NoHostResolver {
    fn resolve_waveform(&self, _hex_id: &str) -> Option<PathBuf> {
        None
    }
    fn resolve_sample(&self, _hex_id: &str, _raw_id: &[u8; 32]) -> Result<Option<Found>, String> {
        Ok(None)
    }
}

fn encode_verbatim_flac(pcm: &[i16]) -> (Vec<u8>, Vec<u32>) {
    let block_size = 1024usize;
    let mut data = Vec::with_capacity(pcm.len() * 2 + 256);
    let mut table = Vec::with_capacity(pcm.len() / block_size + 2);
    table.push(0u32);
    for (idx, chunk) in pcm.chunks(block_size).enumerate() {
        // Block size code 10 = 1024 samples; sample rate code 10 = 48 kHz; mono (0), 16-bit (4 << 1).
        let mut frame = Vec::with_capacity(chunk.len() * 2 + 16);
        frame.extend_from_slice(&[0xFF, 0xF8, (10 << 4) | 10, 4 << 1]);
        let mut num = [0u8; 7];
        let nlen = flac::coded_number(idx as u32, &mut num);
        frame.extend_from_slice(&num[..nlen]);
        frame.push(flac::crc8(&frame));
        // Subframe header 0x02 = verbatim subframe (type 1 << 1), followed by raw 16-bit big-endian samples.
        frame.push(0x02);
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

fn write_streaming_fixture(dir: &Path, num_samples: usize, frames_per_sample: usize) -> (PathBuf, String) {
    assert_eq!(frames_per_sample % 1024, 0);
    std::fs::create_dir_all(dir).unwrap();
    let mut pack_bytes = vec![0u8; PAGE];
    pack::write_pack_header(&mut pack_bytes).unwrap();
    let mut entries = Vec::new();
    let mut ids = Vec::new();
    let mut scratch = VerifyScratch::new();

    for k in 0..num_samples {
        let hz = 130.81 * 2.0f64.powf(k as f64 / 4.0);
        let pcm: Vec<i16> = (0..frames_per_sample)
            .map(|i| {
                let t = i as f64 / 48_000.0;
                ((-t * 0.6).exp() * (std::f64::consts::TAU * hz * t).sin() * 22_000.0) as i16
            })
            .collect();
        let (frame_data, table) = encode_verbatim_flac(&pcm);
        let params = RecordParams {
            channels: 1,
            rate: 48_000,
            block_size: 1024,
            frames: pcm.len() as u32,
            window: 0,
            credit: "ring cap test",
            frame_data: &frame_data,
            table: &table,
        };
        let rlen = pack::record_len(&params).unwrap();
        let offset = pack_bytes.len() as u64;
        let mut rec = vec![0u8; rlen];
        let info = pack::write_record(&params, &mut scratch, &mut rec).unwrap();
        pack_bytes.extend_from_slice(&rec);
        entries.push(IndexEntry { id: info.id, offset, length: rlen as u64, preload: u64::from(info.head_len) + u64::from(info.window_bytes) });
        ids.push(info.id);
    }

    let tlen = pack::trailer_len(entries.len()).unwrap();
    let toff = pack_bytes.len() as u64;
    let mut trailer = vec![0u8; tlen];
    pack::write_trailer(&entries, toff, &mut trailer).unwrap();
    pack_bytes.extend_from_slice(&trailer);
    std::fs::write(dir.join("ep.osp"), &pack_bytes).unwrap();

    let span = (88 / num_samples).max(1) as u8;
    let banks: Vec<KeyBank> = (0..num_samples)
        .map(|k| KeyBank {
            key_lo: 21 + k as u8 * span,
            key_hi: if k + 1 == num_samples { 108 } else { (20 + (k + 1) as u8 * span).min(108) },
            vel_lo: 1,
            vel_hi: 127,
            root: (21 + k as u8 * span + span / 2).min(108),
            sample: k as u16,
            ..Default::default()
        })
        .collect();
    let wf_len = waveform::file_len(&banks, &ids).unwrap();
    let mut wf_buf = vec![0u8; wf_len];
    waveform::build(&banks, &ids, &mut wf_buf).unwrap();
    std::fs::write(dir.join("ep.owf"), &wf_buf).unwrap();

    let model_id = "com.example.ep.ring-cap".to_owned();
    let doc_path = dir.join("ep.json");
    let doc = json!({
        "format": item::TYPE,
        "version": 1,
        "info": { "id": model_id, "name": "Ring Cap EP", "fits": { "type": 0 } },
        "source": "sampled",
        "notes": { "waveform": "ep.owf", "level": 1.0 }
    });
    std::fs::write(&doc_path, doc.to_string()).unwrap();
    (doc_path, model_id)
}

fn factory() -> &'static clap_plugin_factory {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        // SAFETY: one-time CLAP entry init with empty plugin path.
        unsafe {
            assert!(clap_entry.init.unwrap()(c"".as_ptr()));
        }
    });
    // SAFETY: factory returned by `clap_entry.get_factory`.
    unsafe { &*clap_entry.get_factory.unwrap()(CLAP_PLUGIN_FACTORY_ID.as_ptr()).cast() }
}

unsafe extern "C" fn host_get_extension(_: *const clap_host, _: *const c_char) -> *const c_void {
    null()
}
unsafe extern "C" fn noop(_: *const clap_host) {}

struct HostedPlugin {
    plugin: *const clap_plugin,
    _host: Box<clap_host>,
}

impl HostedPlugin {
    fn new() -> Self {
        let host = Box::new(clap_host {
            clap_version: CLAP_VERSION,
            host_data: null_mut(),
            name: c"ring-cap-test".as_ptr(),
            vendor: c"Oscairn".as_ptr(),
            url: c"https://oscairn.org".as_ptr(),
            version: c"0".as_ptr(),
            get_extension: Some(host_get_extension),
            request_restart: Some(noop),
            request_process: Some(noop),
            request_callback: Some(noop),
        });
        let f = factory();
        // SAFETY: valid factory and host pointer.
        let plugin = unsafe {
            let desc = &*f.get_plugin_descriptor.unwrap()(f, 0);
            let p = f.create_plugin.unwrap()(f, &*host, desc.id);
            assert!(!p.is_null() && (*p).init.unwrap()(p));
            p
        };
        Self { plugin, _host: host }
    }

    fn ext<T>(&self, id: &CStr) -> &T {
        // SAFETY: live plugin and valid extension id.
        unsafe {
            let p = (*self.plugin).get_extension.unwrap()(self.plugin, id.as_ptr()).cast::<T>();
            assert!(!p.is_null(), "missing extension {id:?}");
            &*p
        }
    }

    fn choose(&self, id: &str, path: &Path) {
        let mut item = sys::oscairn_item::default();
        let copy = |dst: &mut [c_char], s: &str| {
            for (d, &b) in dst.iter_mut().zip(s.as_bytes()) {
                *d = b as c_char;
            }
        };
        copy(&mut item.id, id);
        copy(&mut item.sha256, &"a".repeat(64));
        copy(&mut item.path, path.to_str().unwrap());
        let picker = CString::new(PICKER).unwrap();
        let kind = CString::new(item::TYPE).unwrap();
        let mut msg = [0 as c_char; 256];
        let ic = self.ext::<sys::oscairn_plugin_item_choice>(sys::ids::OSCAIRN_EXT_ITEM_CHOICE);
        // SAFETY: live plugin and valid buffers.
        let ok = unsafe { ic.set_item.unwrap()(self.plugin, picker.as_ptr(), kind.as_ptr(), &item, msg.as_mut_ptr(), msg.len() as u32) };
        assert!(ok, "set_item failed");
    }

    fn memory(&self) -> sys::oscairn_memory_t {
        let ext = self.ext::<sys::oscairn_plugin_memory>(sys::ids::OSCAIRN_EXT_MEMORY);
        // SAFETY: live plugin and valid output struct.
        unsafe {
            let mut info = sys::oscairn_memory_t::default();
            assert!(ext.estimate.unwrap()(self.plugin, 48_000.0, 128, &mut info));
            info
        }
    }
}

impl Drop for HostedPlugin {
    fn drop(&mut self) {
        // SAFETY: live plugin destroyed once.
        unsafe {
            (*self.plugin).destroy.unwrap()(self.plugin);
        }
    }
}

#[test]
fn default_64_ring_pool_and_env_cap_memory_and_no_alloc() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = std::env::temp_dir().join(format!("oscairn-ep-ring-cap-mem-{}", std::process::id()));
    let (doc_path, model_id) = write_streaming_fixture(&dir, 4, 32_768);

    // 1. Default 64-ring pool (~1 MiB, saving 1 MiB vs legacy 128-ring POOL_BYTES).
    std::env::remove_var("OSCAIRN_MAX_STREAM_RINGS");
    assert_eq!(DEFAULT_STREAM_RINGS, 64);
    assert_eq!(stream_ring_cap(DEFAULT_STREAM_RINGS), 64);
    let bytes_64 = pool_bytes_for(64);
    assert!((1_000_000..=1_150_000).contains(&bytes_64), "64-ring pool must be ~1 MiB, got {bytes_64} B");
    assert_eq!(bytes_64 * 2, POOL_BYTES, "64-ring pool must save 50% (1 MiB) vs legacy 128-ring POOL_BYTES");

    {
        let h = HostedPlugin::new();
        h.choose(&model_id, &doc_path);
        let mem = h.memory();
        assert_eq!(mem.context_bytes, Engine::BYTES as u64 + bytes_64 as u64, "oscairn.memory must report exact pool_bytes_for(64)");
        assert!(mem.asset_bytes > 0);
    }

    // 2. OSCAIRN_MAX_STREAM_RINGS=16 caps ring pool to 16 rings (~256 KiB) and stays strictly no_alloc under stealing.
    std::env::set_var("OSCAIRN_MAX_STREAM_RINGS", "16");
    assert_eq!(stream_ring_cap(DEFAULT_STREAM_RINGS), 16);
    let bytes_16 = pool_bytes_for(16);
    assert_eq!(bytes_16 * 4, bytes_64);

    {
        let h = HostedPlugin::new();
        h.choose(&model_id, &doc_path);
        let mem = h.memory();
        assert_eq!(mem.context_bytes, Engine::BYTES as u64 + bytes_16 as u64, "oscairn.memory must report exact pool_bytes_for(16)");

        // Activate and trigger 24 distinct streaming notes (> 16 ring cap) on the audio thread with zero allocations.
        // SAFETY: live plugin called in CLAP lifecycle order.
        unsafe {
            let p = &*h.plugin;
            assert!(p.activate.unwrap()(p, 48_000.0, 1, 128) && p.start_processing.unwrap()(p));

            struct EventBatch {
                events: [clap_event_note; 2],
                len: u32,
            }
            unsafe extern "C" fn size(l: *const clap_input_events) -> u32 {
                // SAFETY: `ctx` points to our `EventBatch`.
                unsafe { (*(*l).ctx.cast::<EventBatch>()).len }
            }
            unsafe extern "C" fn get(l: *const clap_input_events, i: u32) -> *const clap_event_header {
                // SAFETY: `ctx` points to our `EventBatch`, `i < len`.
                unsafe { std::ptr::from_ref(&(*(*l).ctx.cast::<EventBatch>()).events[i as usize]).cast() }
            }
            unsafe extern "C" fn push(_: *const clap_output_events, _: *const clap_event_header) -> bool {
                true
            }

            let mut channels = [[0.0f32; 128]; 2];
            let before = CALLS.get();
            for blk in 0..160usize {
                let mut batch = EventBatch {
                    events: [
                        clap_event_note {
                            header: clap_event_header { size: size_of::<clap_event_note>() as u32, time: 0, space_id: 0, type_: CLAP_EVENT_NOTE_ON, flags: 0 },
                            note_id: 0,
                            port_index: 0,
                            channel: 0,
                            key: 60,
                            velocity: 0.8,
                        },
                        clap_event_note {
                            header: clap_event_header { size: size_of::<clap_event_note>() as u32, time: 0, space_id: 0, type_: CLAP_EVENT_NOTE_OFF, flags: 0 },
                            note_id: 0,
                            port_index: 0,
                            channel: 0,
                            key: 60,
                            velocity: 0.5,
                        },
                    ],
                    len: 0,
                };
                // Strike 24 distinct keys spaced 4 blocks (~10.7 ms) apart, releasing early keys so stealing fires cleanly.
                if blk % 4 == 0 && blk / 4 < 24 {
                    let n = (blk / 4) as i32;
                    batch.events[0].note_id = n + 1;
                    batch.events[0].key = 36 + n as i16;
                    batch.len = 1;
                    if (4..12).contains(&n) {
                        batch.events[1].note_id = n - 3;
                        batch.events[1].key = 36 + (n - 4) as i16;
                        batch.len = 2;
                    }
                }
                let [l, r] = &mut channels;
                let mut data = [l.as_mut_ptr(), r.as_mut_ptr()];
                let mut out = clap_audio_buffer { data32: data.as_mut_ptr(), data64: null_mut(), channel_count: 2, latency: 0, constant_mask: 0 };
                let in_events = clap_input_events { ctx: std::ptr::from_ref(&batch).cast_mut().cast(), size: Some(size), get: Some(get) };
                let out_events = clap_output_events { ctx: null_mut(), try_push: Some(push) };
                let process = clap_process {
                    steady_time: -1,
                    frames_count: 128,
                    transport: null(),
                    audio_inputs: null(),
                    audio_outputs: &mut out,
                    audio_inputs_count: 0,
                    audio_outputs_count: 1,
                    in_events: &in_events,
                    out_events: &out_events,
                };
                p.process.unwrap()(p, &process);
                assert!(channels[0].iter().all(|x| x.is_finite()) && channels[1].iter().all(|x| x.is_finite()));
            }
            assert_eq!(CALLS.get(), before, "ring-capped audio thread with stealing must never allocate or free");

            p.stop_processing.unwrap()(p);
            p.deactivate.unwrap()(p);
        }
    }

    std::env::remove_var("OSCAIRN_MAX_STREAM_RINGS");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ring_aware_stealing_prefers_oldest_quietest_releasing_streaming_voice() {
    let dir = std::env::temp_dir().join(format!("oscairn-ep-ring-steal-{}", std::process::id()));
    let (doc_path, model_id) = write_streaming_fixture(&dir, 4, 49_152);
    let (model, _) = item::load(&doc_path, &model_id, &NoHostResolver).unwrap();
    assert!(model.streams());

    // Cap pool at 16 rings while polyphony is 64 (simulating OSCAIRN_MAX_STREAM_RINGS=16).
    let (streamer, streams) = Streamer::with_capacity(16).unwrap();
    streams.offline_switch().set(true);
    let mut engine = Engine::new(48_000.0, Settings { kind: Kind::Tine, noise: 0.0, polyphony: 64, ..Settings::default() });
    engine.set_streams(Some(Box::new(streams)));
    engine.set_loaded_model(Some(Box::new(model)));
    assert_eq!(engine.stream_capacity(), 16);

    // 1. Strike 16 distinct keys, releasing the first 4 (ids 1..=4) while keeping ids 5..=16 held.
    for i in 1..=16i32 {
        let key = 35 + i as i16;
        let vel = if i == 1 { 0.4 } else { 0.85 };
        engine.note_on(Note { id: i, port: 0, channel: 0, key }, vel, |_| ());
    }
    for i in 1..=4i32 {
        let key = 35 + i as i16;
        engine.note_off(Note { id: i, port: 0, channel: 0, key }, 0.5);
    }
    if engine.take_stream_wake() {
        streamer.wake();
    }
    assert_eq!(engine.streaming_voices(), 16);

    // Render 2 blocks (~5.3 ms) so the releasing voices decay slightly while still sounding.
    let mut l = [0.0f32; 128];
    let mut r = [0.0f32; 128];
    let mut ended_ids = Vec::new();
    for _ in 0..2 {
        engine.render(&mut l, &mut r, |n| ended_ids.push(n.id));
        if engine.take_stream_wake() {
            streamer.wake();
        }
    }

    // 2. Strike key 17: rings are full (16/16), so voice 1 (oldest & quietest releasing) must be stolen cleanly.
    engine.note_on(Note { id: 17, port: 0, channel: 0, key: 52 }, 0.9, |n| ended_ids.push(n.id));
    // Render 8 blocks (~21 ms > 4 ms fade-out) so voice 1 finishes fading cleanly and releases its ring.
    for _ in 0..8 {
        engine.render(&mut l, &mut r, |n| ended_ids.push(n.id));
        if engine.take_stream_wake() {
            streamer.wake();
        }
        assert!(l.iter().all(|s| s.is_finite()) && r.iter().all(|s| s.is_finite()));
    }
    assert!(ended_ids.contains(&1), "oldest/quietest releasing streaming voice (id 1) must be stolen first; ended={ended_ids:?}");
    for held_id in 5..=16i32 {
        assert!(!ended_ids.contains(&held_id), "held voice {held_id} must not be stolen while releasing voices exist");
    }

    // Give the I/O thread a moment to reclaim the released ring, then strike key 18 and stream past 250 ms.
    std::thread::sleep(std::time::Duration::from_millis(10));
    engine.note_on(Note { id: 18, port: 0, channel: 0, key: 53 }, 0.9, |n| ended_ids.push(n.id));
    if engine.take_stream_wake() {
        streamer.wake();
    }
    assert!(engine.streaming_voices() <= 16, "streaming voices must never exceed ring pool capacity");
    assert_eq!(engine.streaming_voices(), 16, "reclaimed ring must be acquired by new streaming voice 18");

    // Render 0.4 s (19,200 frames > 250 ms preload window) and confirm 0 underruns and audible sustain tail.
    let mut tail_energy = 0.0f64;
    for blk in 0..(19_200 / 128) {
        engine.render(&mut l, &mut r, |_| ());
        if engine.take_stream_wake() {
            streamer.wake();
        }
        assert!(l.iter().all(|s| s.is_finite()) && r.iter().all(|s| s.is_finite()));
        if blk >= 110 {
            tail_energy += l.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>();
        }
    }
    assert_eq!(engine.stream_underruns(), 0, "ring-capped stealing must cause 0 underruns");
    assert!(tail_energy > 0.05, "streamed sustain tail must remain strongly audible");

    let _ = std::fs::remove_dir_all(&dir);
}
