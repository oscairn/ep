// SPDX-License-Identifier: AGPL-3.0-or-later
//! Oscairn EP as a CLAP instrument, on the Oscairn plugin SDK: the parameters, the notes and pedal, the chosen model
//! and the saved state around `oscairn-ep-core`.

mod choice;
pub mod item;

pub use choice::PICKER;
use choice::{Item, Shared};
use oscairn_ep_core::{Cabinet, ClavinetPickup, ClavinetRocker, Engine, Kind, Settings, TremoloShape, MAX_POLYPHONY};
use oscairn_plugin::clap_sys::entry::clap_plugin_entry;
use oscairn_plugin::clap_sys::events::{CLAP_NOTE_EXPRESSION_TUNING, CLAP_NOTE_EXPRESSION_VOLUME};
use oscairn_plugin::clap_sys::factory::plugin_factory::{clap_plugin_factory, CLAP_PLUGIN_FACTORY_ID};
use oscairn_plugin::clap_sys::host::clap_host;
use oscairn_plugin::clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use oscairn_plugin::sys::oscairn_role::{OSCAIRN_ROLE_HIGH_GAIN, OSCAIRN_ROLE_LEVEL, OSCAIRN_ROLE_LOW_GAIN};
use oscairn_plugin::{
    Asset, AudioPort, Block, Class, Descriptor, Event, Factory, Host, Memory, Note, NotePort, Param, Params, Plugin, Status, VoiceContext, VoiceNote,
    CLAP_VERSION,
};
use oscairn_sample_io::{stream_ring_cap, Streamer};
use oscairn_sample_playback::stream::pool_bytes_for;
use serde::{Deserialize, Serialize};
use std::ffi::{c_char, c_void, CStr};
use std::ptr::null;
use std::sync::Arc;

/// The Type parameter, which the model picker's filter names.
pub const TYPE_PARAM: u32 = 1;
/// Default streaming ring pool capacity (64 rings ≈ 1 MiB), capped by `OSCAIRN_MAX_STREAM_RINGS` when set.
pub const DEFAULT_STREAM_RINGS: usize = 64;

pub struct Ep {
    host: Host,
    /// While active.
    engine: Option<Box<Engine>>,
    /// Active disk-streaming I/O handle (only created when a large streaming model is loaded).
    streamer: Option<Box<Streamer>>,
    shared: Arc<Shared>,
    /// Host voice-budget cap (0: no cap beyond Polyphony).
    voice_limit: usize,
}

/// The choice in the state's body (RFC 0052); the built-in model leaves the body empty.
#[derive(Serialize, Deserialize)]
struct SavedChoice {
    picker: String,
    #[serde(rename = "type")]
    kind: String,
    id: String,
    sha256: String,
}

const CABINET_LABELS: [&str; 6] = ["Model", "Direct", "Suitcase 4x10", "Twin", "Wurli 200A", "Clavinet D6"];
const TREMOLO_SHAPE_LABELS: [&str; 6] = ["Model", "Suitcase Optical", "Reed Optical", "Sine", "Triangle", "Square"];

fn cabinet_param(v: f32) -> Option<Cabinet> {
    match (v.max(0.0) as usize).min(5) {
        0 => None,
        1 => Some(Cabinet::Direct),
        2 => Some(Cabinet::Suitcase4x10),
        3 => Some(Cabinet::Twin),
        4 => Some(Cabinet::Wurli200a),
        _ => Some(Cabinet::ClavinetD6),
    }
}

fn tremolo_shape_param(v: f32) -> Option<TremoloShape> {
    match (v.max(0.0) as usize).min(5) {
        0 => None,
        1 => Some(TremoloShape::OpticalSuitcase),
        2 => Some(TremoloShape::OpticalReed),
        3 => Some(TremoloShape::Sine),
        4 => Some(TremoloShape::Triangle),
        _ => Some(TremoloShape::Square),
    }
}

fn settings(params: &Params) -> Settings {
    let p = |id| params.get(id) as f32;
    Settings {
        kind: Kind::from_value(p(TYPE_PARAM)),
        level: p(2),
        velocity: p(3),
        polyphony: p(4) as usize,
        hardness: p(5),
        bell: p(6),
        decay: p(7),
        pickup_distance: p(8),
        pickup_symmetry: p(9),
        damper: p(10),
        noise: p(11),
        bass: p(12),
        treble: p(13),
        drive: p(14),
        tremolo_depth: p(15),
        tremolo_rate: p(16),
        tremolo_stereo: p(17) >= 0.5,
        pitch_bend_range: p(18),
        clavinet_pickup: ClavinetPickup::from_value(p(19)),
        clavinet_mute: p(20),
        clavinet_rocker: ClavinetRocker { brilliant: p(21) >= 0.5, treble: p(22) >= 0.5, medium: p(23) >= 0.5, soft: p(24) >= 0.5 },
        cabinet: cabinet_param(p(25)),
        tremolo_shape: tremolo_shape_param(p(26)),
    }
}

fn core_note(n: Note) -> oscairn_ep_core::Note {
    oscairn_ep_core::Note { id: n.id, port: n.port, channel: n.channel, key: n.key }
}

impl Ep {
    /// The engine, with the parameters and the model as they are now.
    fn current(&mut self, params: &Params) -> Option<&mut Engine> {
        let engine = self.engine.as_deref_mut()?;
        engine.set(settings(params));
        if let Some((streamer, streams)) = self.shared.take_streaming() {
            debug_assert!(self.streamer.is_none());
            self.streamer = Some(streamer);
            engine.set_streams(Some(streams));
        }
        if !self.shared.has_old() {
            if let Some(old) = engine.retired() {
                self.shared.give_back(old);
                self.host.request_callback();
            }
        }
        if !engine.is_changing() && !engine.has_retired() {
            if let Some(model) = self.shared.take() {
                engine.set_loaded_model(model);
                if !self.shared.has_old() {
                    if let Some(old) = engine.retired() {
                        self.shared.give_back(old);
                        self.host.request_callback();
                    }
                }
            }
        }
        Some(engine)
    }
}

/// Tells the host a note is over, `at` frames into the run.
fn end(block: &mut Block, note: oscairn_ep_core::Note, at: usize) {
    block.note_end(Note { id: note.id, port: note.port, channel: note.channel, key: note.key }, at as u32);
}

impl Plugin for Ep {
    const DESCRIPTOR: Descriptor = Descriptor {
        id: c"org.oscairn.ep",
        name: c"Oscairn EP",
        vendor: c"Oscairn",
        url: c"https://github.com/oscairn/ep",
        version: match CStr::from_bytes_with_nul(concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes()) {
            Ok(v) => v,
            Err(_) => panic!("a version with a NUL"),
        },
        description: c"Electric pianos, physically modeled: struck tines, reeds and strings with their pickups and preamp",
        features: &[c"instrument", c"electric-piano", c"stereo"],
    };
    const PARAMS: &'static [Param] = &[
        Param::new(TYPE_PARAM, "Type", 0.0, 2.0, 0.0).labels(&Kind::NAMES).module("Tone").priority(1),
        Param::new(2, "Level", -48.0, 12.0, 0.0).unit("dB").module("Tone").role(OSCAIRN_ROLE_LEVEL).priority(2),
        Param::new(3, "Velocity", 0.0, 1.0, 0.5).module("Tone").priority(12),
        Param::new(4, "Polyphony", 1.0, MAX_POLYPHONY as f64, MAX_POLYPHONY as f64).stepped().module("Tone").priority(17),
        Param::new(5, "Hardness", 0.0, 1.0, 0.5).module("Tone").priority(4),
        Param::new(6, "Bell", 0.0, 1.0, 0.5).module("Tone").priority(3),
        Param::new(7, "Decay", 0.0, 1.0, 0.5).module("Tone").priority(11),
        Param::new(8, "Pickup Distance", 0.0, 1.0, 0.5).module("Pickup").priority(5),
        Param::new(9, "Pickup Symmetry", 0.0, 1.0, 0.5).module("Pickup").priority(6),
        Param::new(10, "Damper", 0.0, 1.0, 0.5).module("Damper").priority(13),
        Param::new(11, "Key-Off Noise", 0.0, 1.0, 0.5).module("Damper").priority(14),
        Param::new(12, "Bass", -15.0, 15.0, 0.0).unit("dB").module("Preamp").role(OSCAIRN_ROLE_LOW_GAIN).priority(8),
        Param::new(13, "Treble", -15.0, 15.0, 0.0).unit("dB").module("Preamp").role(OSCAIRN_ROLE_HIGH_GAIN).priority(9),
        Param::new(14, "Drive", 0.0, 1.0, 0.0).module("Preamp").priority(7),
        Param::new(15, "Tremolo Depth", 0.0, 1.0, 0.0).module("Tremolo").priority(10),
        Param::new(16, "Tremolo Rate", 0.1, 12.0, 5.0).unit("Hz").module("Tremolo").priority(15),
        Param::new(17, "Tremolo Mode", 0.0, 1.0, 1.0).labels(&["Mono", "Stereo"]).module("Tremolo").priority(16),
        Param::new(18, "Pitch Bend Range", 0.0, 24.0, 2.0).stepped().unit("st").module("Tone").priority(18),
        Param::new(19, "Clavinet Pickup", 0.0, 3.0, 0.0).labels(&ClavinetPickup::NAMES).module("Pickup").priority(19),
        Param::new(20, "Mute Bar", 0.0, 1.0, 0.0).module("Damper").priority(20),
        Param::new(21, "Rocker Brilliant", 0.0, 1.0, 0.0).labels(&["Off", "On"]).module("Preamp").priority(21),
        Param::new(22, "Rocker Treble", 0.0, 1.0, 0.0).labels(&["Off", "On"]).module("Preamp").priority(22),
        Param::new(23, "Rocker Medium", 0.0, 1.0, 0.0).labels(&["Off", "On"]).module("Preamp").priority(23),
        Param::new(24, "Rocker Soft", 0.0, 1.0, 0.0).labels(&["Off", "On"]).module("Preamp").priority(24),
        Param::new(25, "Cabinet", 0.0, 5.0, 0.0).labels(&CABINET_LABELS).module("Preamp").priority(25),
        Param::new(26, "Tremolo Shape", 0.0, 5.0, 0.0).labels(&TREMOLO_SHAPE_LABELS).module("Tremolo").priority(26),
    ];
    const AUDIO_OUTPUTS: &'static [AudioPort] = &[AudioPort::STEREO];
    const NOTE_INPUTS: &'static [NotePort] = &[NotePort::CLAP_AND_MIDI];
    const DECLARES_MEMORY: bool = true;
    const LISTS_ASSETS: bool = true;
    const VOICE_BUDGET: bool = true;
    const HONORS_VOLUME: bool = true;

    fn new(host: Host) -> Ep {
        Ep { host, engine: None, streamer: None, shared: Shared::starting(), voice_limit: 0 }
    }
    fn accepts_rate(rate: f64) -> bool {
        (8000.0..=384_000.0).contains(&rate)
    }
    fn activate(&mut self, rate: f64, _max_frames: u32) {
        self.streamer = None;
        self.shared.reset_streaming();
        let mut engine = Box::new(Engine::new(rate as f32, Settings::default()));
        let model = self.shared.model();
        if model.as_deref().is_some_and(oscairn_ep_core::LoadedModel::streams) {
            let rings = stream_ring_cap(DEFAULT_STREAM_RINGS);
            if let Ok((streamer, streams)) = Streamer::with_capacity(rings) {
                let cap = streams.capacity();
                self.streamer = Some(Box::new(streamer));
                self.shared.mark_streaming(cap);
                engine.set_streams(Some(Box::new(streams)));
            }
        }
        engine.set_loaded_model(model);
        engine.set_voice_limit(self.voice_limit);
        self.engine = Some(engine);
    }
    fn deactivate(&mut self) {
        self.engine = None;
        self.streamer = None;
        self.shared.reset_streaming();
        self.shared.collect();
    }
    fn reset(&mut self) {
        if let Some(engine) = &mut self.engine {
            engine.reset();
        }
    }
    fn event(&mut self, event: &Event, block: &mut Block) {
        let Some(engine) = self.current(block.params()) else { return };
        match *event {
            Event::NoteOn { note, velocity } => engine.note_on(core_note(note), velocity as f32, |n| end(block, n, 0)),
            Event::NoteOff { note, velocity } => engine.note_off(core_note(note), velocity as f32),
            Event::Choke(note) => engine.choke(core_note(note)),
            Event::Expression { note, kind: CLAP_NOTE_EXPRESSION_TUNING, value } => {
                engine.set_note_tuning(core_note(note), value as f32);
            }
            Event::Expression { note, kind: CLAP_NOTE_EXPRESSION_VOLUME, value } => {
                engine.set_note_volume(core_note(note), value as f32);
            }
            Event::Midi { data: [status, lsb, msb], .. } if status & 0xf0 == 0xe0 => {
                let raw = (i32::from(msb & 0x7f) << 7) | i32::from(lsb & 0x7f);
                engine.pitch_bend((raw - 8192) as f32 / 8192.0);
            }
            Event::Midi { data: [status, controller, value], .. } if status & 0xf0 == 0xb0 => {
                let channel = core_note(Note { channel: i16::from(status & 0x0f), ..Note::ANY });
                let value = value.min(127);
                match controller {
                    64 => engine.pedal(f32::from(value) / 127.0),
                    66 => engine.sostenuto(value >= 64),
                    120 => engine.choke(channel),
                    121 => {
                        engine.pedal(0.0);
                        engine.sostenuto(false);
                        engine.pitch_bend(0.0);
                    }
                    123..=127 => {
                        engine.pedal(0.0);
                        engine.sostenuto(false);
                        engine.note_off(channel, 0.0);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    fn render(&mut self, block: &mut Block) {
        let frames = block.frames();
        let Some(engine) = self.current(block.params()) else { return };
        // The notes that ended, told once the outputs are given back.
        let mut over = [oscairn_ep_core::Note { id: -1, port: -1, channel: -1, key: -1 }; Engine::VOICES];
        let mut count = 0;
        if let Some([left, right]) = block.outputs::<2>(0) {
            engine.render(left, right, |n| {
                if count < over.len() {
                    over[count] = n;
                    count += 1;
                }
            });
        }
        if engine.take_stream_wake() {
            if let Some(streamer) = &self.streamer {
                streamer.wake();
            }
        }
        for n in &over[..count] {
            end(block, *n, frames);
        }
        if !self.shared.has_old() {
            if let Some(old) = self.engine.as_deref_mut().and_then(Engine::retired) {
                self.shared.give_back(old);
                self.host.request_callback();
            }
        }
    }
    fn on_main_thread(&mut self) {
        self.shared.collect();
    }
    fn status(&self, _input_silent: bool) -> Status {
        if self.engine.as_ref().is_none_or(|e| e.quiet()) {
            Status::Sleep
        } else {
            Status::Continue
        }
    }
    fn save(&self, body: &mut Vec<u8>) {
        if let Some(Item { id, sha256 }) = self.shared.item() {
            let saved = SavedChoice { picker: PICKER.into(), kind: item::TYPE.into(), id, sha256 };
            body.extend(serde_json::to_vec(&saved).unwrap_or_default());
        }
    }
    fn load(&mut self, _version: u32, body: &[u8], _params: &Params) -> Result<(), String> {
        let item = parse_state_body(body)?;
        self.shared.restore(item);
        Ok(())
    }
    fn memory(&self, _rate: f64, _max_frames: u32) -> Option<Memory> {
        let rings = self.shared.stream_rings();
        let stream_pool = if rings > 0 { pool_bytes_for(rings) as u64 } else { 0 };
        Some(Memory { shared_bytes: 0, context_bytes: Engine::BYTES as u64 + stream_pool, asset_bytes: self.shared.sample_bytes() })
    }
    fn assets(&self, out: &mut Vec<Asset>) {
        if let Some(Item { id, sha256 }) = self.shared.item() {
            // The built-in model plays without it.
            out.push(Asset { library: String::new(), path: format!("{}:{id}", item::TYPE), sha256, optional: true });
        }
        for dep in self.shared.deps() {
            out.push(Asset { library: String::new(), path: dep.path, sha256: dep.sha256, optional: true });
        }
    }
    fn set_voice_limits(&mut self, limit: u32, contexts: &[VoiceContext]) {
        let mut cap = limit;
        for c in contexts {
            if c.limit > 0 && (cap == 0 || c.limit < cap) {
                cap = c.limit;
            }
        }
        self.voice_limit = cap as usize;
        if let Some(engine) = &mut self.engine {
            engine.set_voice_limit(self.voice_limit);
        }
    }
    fn active_voices(&self) -> (u32, f64) {
        (self.engine.as_ref().map_or(0, |e| e.sounding() as u32), 0.0)
    }
    fn voice_notes(&self, out: &mut [VoiceNote]) -> usize {
        let Some(engine) = &self.engine else { return 0 };
        let mut n = 0;
        for (slot, (note, loudness)) in out.iter_mut().zip(engine.active_notes()) {
            *slot = VoiceNote { note_id: note.id, port_index: note.port, channel: note.channel, key: note.key, voices: 1, loudness };
            n += 1;
        }
        n
    }
}

static SDK: Factory = Factory::new(&[Class::of::<Ep>()]);

/// The SDK's factory.
fn sdk() -> &'static clap_plugin_factory {
    // SAFETY: the SDK's table for this id, which lives as long as the binary.
    unsafe { &*SDK.get(CLAP_PLUGIN_FACTORY_ID.as_ptr()).cast::<clap_plugin_factory>() }
}

unsafe extern "C" fn plugin_count(_: *const clap_plugin_factory) -> u32 {
    // SAFETY: the SDK's function and its own factory, as in the two below.
    sdk().get_plugin_count.map_or(0, |f| unsafe { f(sdk()) })
}

unsafe extern "C" fn plugin_descriptor(_: *const clap_plugin_factory, index: u32) -> *const clap_plugin_descriptor {
    // SAFETY: as plugin_count.
    sdk().get_plugin_descriptor.map_or(null(), |f| unsafe { f(sdk(), index) })
}

unsafe extern "C" fn create_plugin(_: *const clap_plugin_factory, host: *const clap_host, id: *const c_char) -> *const clap_plugin {
    // SAFETY: as plugin_count, with the host's arguments; `give` takes what the SDK made for it.
    unsafe { choice::give(sdk().create_plugin.map_or(null(), |f| f(sdk(), host, id)), host) }
}

static FACTORY: clap_plugin_factory =
    clap_plugin_factory { get_plugin_count: Some(plugin_count), get_plugin_descriptor: Some(plugin_descriptor), create_plugin: Some(create_plugin) };

unsafe extern "C" fn get_factory(id: *const c_char) -> *const c_void {
    // SAFETY: the host's terminated id.
    if !id.is_null() && unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
        return std::ptr::from_ref(&FACTORY).cast();
    }
    null()
}

/// The CLAP entry point.
#[no_mangle]
#[allow(non_upper_case_globals)]
pub static clap_entry: clap_plugin_entry =
    clap_plugin_entry { clap_version: CLAP_VERSION, init: Some(Factory::init), deinit: Some(Factory::deinit), get_factory: Some(get_factory) };

fn parse_state_body(body: &[u8]) -> Result<Option<Item>, String> {
    const MAX_STATE_BODY: usize = 4096;
    if body.is_empty() {
        return Ok(None);
    }
    if body.len() > MAX_STATE_BODY {
        return Err("the state's model choice is too large".into());
    }
    let saved: SavedChoice = serde_json::from_slice(body).map_err(|e| format!("the state's model: {e}"))?;
    if saved.picker != PICKER || saved.kind != item::TYPE {
        return Err("the state's model choice is for another picker or type".into());
    }
    if saved.id.is_empty() || saved.id.len() > 64 || saved.id.chars().any(char::is_control) {
        return Err("the state's model id is invalid".into());
    }
    if saved.sha256.len() > 64 || saved.sha256.chars().any(char::is_control) {
        return Err("the state's model hash is invalid".into());
    }
    Ok(Some(Item { id: saved.id, sha256: saved.sha256 }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_state_body_rejects_wrong_picker_empty_id_control_chars_and_oversized_body() {
        assert_eq!(parse_state_body(b""), Ok(None));
        let good = format!(r#"{{"picker":"{PICKER}","type":"{}","id":"com.example.a","sha256":"abc"}}"#, item::TYPE);
        assert_eq!(parse_state_body(good.as_bytes()), Ok(Some(Item { id: "com.example.a".into(), sha256: "abc".into() })));

        let wrong_picker = format!(r#"{{"picker":"other","type":"{}","id":"com.example.a","sha256":"abc"}}"#, item::TYPE);
        assert!(parse_state_body(wrong_picker.as_bytes()).is_err());

        let wrong_type = format!(r#"{{"picker":"{PICKER}","type":"org.oscairn.other","id":"com.example.a","sha256":"abc"}}"#);
        assert!(parse_state_body(wrong_type.as_bytes()).is_err());

        let empty_id = format!(r#"{{"picker":"{PICKER}","type":"{}","id":"","sha256":"abc"}}"#, item::TYPE);
        assert!(parse_state_body(empty_id.as_bytes()).is_err());

        let ctrl_id = format!(r#"{{"picker":"{PICKER}","type":"{}","id":"bad\nid","sha256":"abc"}}"#, item::TYPE);
        assert!(parse_state_body(ctrl_id.as_bytes()).is_err());

        let huge = format!("{}{good}", " ".repeat(5000));
        assert!(parse_state_body(huge.as_bytes()).is_err());
    }

    #[test]
    fn rapid_model_swaps_do_not_drop_previous_model_on_audio_thread() {
        use oscairn_ep_core::{LoadedModel, Model, SampleBank, SampleRegion, SourceKind};
        use oscairn_sample_playback::SampleView;

        let make_model = || -> (LoadedModel, Arc<Vec<i16>>) {
            let view = SampleView::whole(&vec![1000i16; 256], 1, 48_000.0).unwrap();
            let buf = view.buffers().next().unwrap().clone();
            let region = SampleRegion {
                key_lo: 0,
                key_hi: 127,
                vel_lo: 1,
                vel_hi: 127,
                root: 60,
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
            (LoadedModel { model: Model::built_in(Kind::Tine), source: SourceKind::Sampled, samples: Some(bank), voicing: None }, buf)
        };

        let (m0, buf0) = make_model();
        let (m1, _buf1) = make_model();
        let (m2, _buf2) = make_model();

        let shared = Shared::starting();
        let mut engine = Box::new(Engine::new(48_000.0, Settings::default()));
        engine.set_loaded_model(Some(Box::new(m0)));
        assert_eq!(Arc::strong_count(&buf0), 2);

        unsafe extern "C" fn noop(_: *const clap_host) {}
        let clap_host = clap_host {
            clap_version: CLAP_VERSION,
            host_data: std::ptr::null_mut(),
            name: c"test".as_ptr(),
            vendor: c"".as_ptr(),
            url: c"".as_ptr(),
            version: c"0".as_ptr(),
            get_extension: None,
            request_restart: Some(noop),
            request_process: Some(noop),
            request_callback: Some(noop),
        };
        // SAFETY: `Host` is a newtype around `*const clap_host`; `&clap_host` outlives `ep`.
        let host: Host = unsafe { std::mem::transmute::<*const clap_host, Host>(&clap_host) };
        let mut ep = Ep { host, engine: Some(engine), streamer: None, shared: shared.clone(), voice_limit: 0 };
        let params = Params::new(Ep::PARAMS);

        // Main thread stages m1; first audio-thread `current()` call (as in `Ep::event`) installs m1, retiring m0 into engine.
        shared.stage_for_test(Some(m1));
        assert!(ep.current(&params).is_some());
        assert_eq!(Arc::strong_count(&buf0), 2, "m0 must not be dropped during first current()");

        // Before `Ep::render` runs, main thread stages m2; second `current()` call must NOT overwrite engine.old and drop m0 on the audio thread!
        shared.stage_for_test(Some(m2));
        assert!(ep.current(&params).is_some());
        assert_eq!(Arc::strong_count(&buf0), 2, "m0 must not be dropped on the audio thread before main-thread collect()");

        // Once main thread collects retired models, m0 is freed off the audio thread.
        shared.collect();
        assert_eq!(Arc::strong_count(&buf0), 1, "m0 should be freed once main thread collects");
    }
}
