// SPDX-License-Identifier: AGPL-3.0-or-later
//! The plugin through its CLAP interface: notes, state, the model picker, the layout, the item type and the docs.

use oscairn_ep::{clap_entry, item, Ep, PICKER, TYPE_PARAM};
use oscairn_plugin::clap_sys::factory::plugin_factory::{clap_plugin_factory, CLAP_PLUGIN_FACTORY_ID};
use oscairn_plugin::clap_sys::host::clap_host;
use oscairn_plugin::clap_sys::plugin::clap_plugin;
use oscairn_plugin::clap_sys::process::{CLAP_PROCESS_CONTINUE, CLAP_PROCESS_SLEEP};
use oscairn_plugin::sys;
use oscairn_plugin::testing::{Harness, Send};
use oscairn_plugin::{Param, Plugin};
use serde_json::{json, Value};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr::null;

const ID: &CStr = c"org.oscairn.ep";
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// Counts this thread's allocations and frees.
struct Counting;
thread_local!(static CALLS: Cell<u64> = const { Cell::new(0) });
// SAFETY: the system's allocator, with a count beside it.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        CALLS.set(CALLS.get() + 1);
        // SAFETY: the caller's.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        CALLS.set(CALLS.get() + 1);
        // SAFETY: the caller's.
        unsafe { System.dealloc(p, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn harness() -> Harness {
    Harness::new(&clap_entry, ID, 48000.0, 512).unwrap()
}

/// Plays blocks of 128 frames, the events in the first one; returns the left side.
fn play(h: &mut Harness, events: &[Send], blocks: usize) -> Vec<f32> {
    let mut all = Vec::new();
    for i in 0..blocks {
        let mut out = [vec![0.0f32; 128], vec![0.0f32; 128]];
        h.process(&mut [], &mut out, if i == 0 { events } else { &[] });
        all.extend_from_slice(&out[0]);
    }
    all
}

fn note() -> Send {
    Send::NoteOn { time: 0, id: 1, key: 48, velocity: 0.8 }
}

fn param(id: u32, value: f64) -> Send {
    Send::Param { time: 0, id, value }
}

fn loud(x: &[f32]) -> bool {
    x.iter().any(|x| x.abs() > 0.01)
}

#[test]
fn a_note_sounds_at_its_sample_ends_once_and_the_plugin_sleeps() {
    let mut h = harness();
    let mut out = [vec![1.0f32; 256], vec![1.0f32; 256]];
    assert_eq!(h.process(&mut [], &mut out, &[]).0, CLAP_PROCESS_SLEEP);
    assert!(out[0].iter().all(|x| *x == 0.0));
    let (status, _) = h.process(&mut [], &mut out, &[Send::NoteOn { time: 100, id: 7, key: 60, velocity: 1.0 }]);
    assert_eq!(status, CLAP_PROCESS_CONTINUE);
    assert!(out[0][..100].iter().all(|x| *x == 0.0) && loud(&out[0][100..]));
    let mut ends = Vec::new();
    let mut status = CLAP_PROCESS_CONTINUE;
    for i in 0..400 {
        let off = [Send::NoteOff { time: 5, id: 7, key: 60 }];
        let (now, ended) = h.process(&mut [], &mut out, if i == 0 { &off } else { &[] });
        ends.extend(ended.iter().map(|e| (e.id, e.key)));
        status = now;
    }
    assert_eq!(ends, [(7, 60)]);
    assert_eq!(status, CLAP_PROCESS_SLEEP);
}

#[test]
fn midi_notes_and_the_sustain_pedal_work() {
    let midi = |a, b, c| Send::Midi { time: 0, data: [a, b, c] };
    let mut h = harness();
    play(&mut h, &[midi(0x90, 48, 100), midi(0xb0, 64, 127)], 40);
    assert!(loud(&play(&mut h, &[midi(0x80, 48, 0)], 200)[24000..]), "the pedal holds the note");
    assert!(!loud(&play(&mut h, &[midi(0xb0, 64, 0)], 200)[24000..]), "and lets it go");
    play(&mut h, &[midi(0x90, 48, 100)], 40);
    assert!(!loud(&play(&mut h, &[midi(0xb1, 123, 0), midi(0xb0, 123, 0)], 200)[24000..]), "all notes off");
}

#[test]
fn wildcard_choke_and_cc120_cc123_release_sustained_notes() {
    let midi = |a, b, c| Send::Midi { time: 0, data: [a, b, c] };
    let cases = [
        ("wildcard NOTE_CHOKE", Send::Choke { time: 0, id: -1, key: -1 }),
        ("CC 120 All Sound Off", midi(0xb0, 120, 0)),
        ("CC 123 All Notes Off", midi(0xb0, 123, 0)),
    ];
    for (label, panic_ev) in cases {
        let mut h = harness();
        // Hold sustain pedal, play key 48 (released under sustain) and key 52 (still held).
        play(
            &mut h,
            &[midi(0xb0, 64, 127), Send::NoteOn { time: 0, id: 1, key: 48, velocity: 0.8 }, Send::NoteOn { time: 0, id: 2, key: 52, velocity: 0.8 }],
            20,
        );
        assert!(loud(&play(&mut h, &[Send::NoteOff { time: 0, id: 1, key: 48 }], 40)[2560..]), "{label}: sustain holds notes");
        let tail = play(&mut h, &[panic_ev], 250);
        assert!(!loud(&tail[tail.len() - 6400..]), "{label}: must silence held and sustained notes");
    }
}

#[test]
fn the_audio_thread_never_allocates() {
    let mut h = harness();
    let mut out = [vec![0.0f32; 128], vec![0.0f32; 128]];
    let mut events: Vec<Send> = (0..90).map(|i| Send::NoteOn { time: i, id: i as i32, key: 20 + i as i16, velocity: 0.9 }).collect();
    events.extend([
        param(TYPE_PARAM, 2.0),
        param(14, 0.7),
        param(4, 9.0),
        param(18, 12.0),
        Send::Midi { time: 120, data: [0xe0, 0x7f, 0x7f] },
        Send::Midi { time: 124, data: [0xb0, 66, 127] },
        Send::Midi { time: 127, data: [0xb0, 64, 127] },
        Send::Volume { time: 127, id: 0, key: 20, value: 0.5 },
    ]);
    let before = CALLS.get();
    for i in 0..200 {
        h.process(&mut [], &mut out, if i % 50 == 0 { &events } else { &[] });
    }
    assert_eq!(CALLS.get(), before);
}

#[test]
fn a_state_brings_back_the_sound() {
    let mut h = harness();
    let mut events: Vec<Send> = Ep::PARAMS.iter().map(|p| param(p.id, p.clamp(p.min + 0.7 * (p.max - p.min)))).collect();
    events.push(param(TYPE_PARAM, 1.0));
    play(&mut h, &events, 1);
    let state = h.save().unwrap();
    let x = play(&mut h, &[note()], 50);
    let mut again = harness();
    assert_ne!(play(&mut harness(), &[note()], 50), x, "the values are not the defaults'");
    assert!(again.load(&state));
    assert_eq!(play(&mut again, &[note()], 50), x);
    assert_eq!(again.save().unwrap(), state);
    // A damaged state is refused and changes nothing.
    assert!(!again.load(&state[..state.len() - 1]) && !again.load(b"other"));
    assert_eq!(again.save().unwrap(), state);
}

/// The parameters the first build had: a saved state and an automation lane name them by these numbers.
#[test]
fn the_parameters_are_permanent() {
    let now: Vec<_> = Ep::PARAMS.iter().map(|p| (p.id, p.name, p.min, p.max, p.default)).collect();
    let first = [
        (1, "Type", 0.0, 2.0, 0.0),
        (2, "Level", -48.0, 12.0, 0.0),
        (3, "Velocity", 0.0, 1.0, 0.5),
        (4, "Polyphony", 1.0, 256.0, 256.0),
        (5, "Hardness", 0.0, 1.0, 0.5),
        (6, "Bell", 0.0, 1.0, 0.5),
        (7, "Decay", 0.0, 1.0, 0.5),
        (8, "Pickup Distance", 0.0, 1.0, 0.5),
        (9, "Pickup Symmetry", 0.0, 1.0, 0.5),
        (10, "Damper", 0.0, 1.0, 0.5),
        (11, "Key-Off Noise", 0.0, 1.0, 0.5),
        (12, "Bass", -15.0, 15.0, 0.0),
        (13, "Treble", -15.0, 15.0, 0.0),
        (14, "Drive", 0.0, 1.0, 0.0),
        (15, "Tremolo Depth", 0.0, 1.0, 0.0),
        (16, "Tremolo Rate", 0.1, 12.0, 5.0),
        (17, "Tremolo Mode", 0.0, 1.0, 1.0),
    ];
    assert_eq!(&now[..first.len()], first);
    assert_eq!(
        &now[first.len()..],
        [
            (18, "Pitch Bend Range", 0.0, 24.0, 2.0),
            (19, "Clavinet Pickup", 0.0, 3.0, 0.0),
            (20, "Mute Bar", 0.0, 1.0, 0.0),
            (21, "Rocker Brilliant", 0.0, 1.0, 0.0),
            (22, "Rocker Treble", 0.0, 1.0, 0.0),
            (23, "Rocker Medium", 0.0, 1.0, 0.0),
            (24, "Rocker Soft", 0.0, 1.0, 0.0),
            (25, "Cabinet", 0.0, 5.0, 0.0),
            (26, "Tremolo Shape", 0.0, 5.0, 0.0),
        ]
    );
    assert_eq!(Ep::PARAMS[0].labels, ["Tine", "Reed", "Clavinet"]);
}

// ---- the model picker, against a host that lists items

struct Item {
    id: String,
    sha256: String,
    path: PathBuf,
}

/// A host with `oscairn.assets/draft-5`.
struct Lister {
    items: Vec<Item>,
    dirty: Cell<u32>,
}

unsafe fn lister<'a>(h: *const clap_host) -> &'a Lister {
    // SAFETY: the test's host, its data a Lister that outlives the plugin.
    unsafe { &*(*h).host_data.cast::<Lister>() }
}

fn copy(s: &str, to: &mut [c_char]) {
    for (to, from) in to.iter_mut().zip(s.bytes().chain([0])) {
        *to = from as c_char;
    }
}

fn c_item(i: &Item) -> sys::oscairn_item {
    let mut item = sys::oscairn_item { version: 1, ..Default::default() };
    copy(item::TYPE, &mut item.type_);
    copy(&i.id, &mut item.id);
    copy(&i.sha256, &mut item.sha256);
    copy(i.path.to_str().unwrap(), &mut item.path);
    item
}

unsafe extern "C" fn item_count(h: *const clap_host, kind: *const c_char, version: u32) -> u32 {
    // SAFETY: the plugin's terminated string.
    assert_eq!((unsafe { CStr::from_ptr(kind) }.to_str(), version), (Ok(item::TYPE), 1));
    // SAFETY: our host.
    unsafe { lister(h) }.items.len() as u32
}

unsafe extern "C" fn item_get(h: *const clap_host, index: u32, out: *mut sys::oscairn_item) -> bool {
    // SAFETY: our host, and the plugin's struct.
    unsafe { lister(h).items.get(index as usize).map(|i| *out = c_item(i)).is_some() }
}

unsafe extern "C" fn mark_dirty(h: *const clap_host) {
    // SAFETY: our host.
    let l = unsafe { lister(h) };
    l.dirty.set(l.dirty.get() + 1);
}

static ASSETS: sys::oscairn_host_assets =
    sys::oscairn_host_assets { resolve: None, library_root: None, create: None, resolve_sample: None, item_count: Some(item_count), item_get: Some(item_get) };
static STATE: oscairn_plugin::clap_sys::ext::state::clap_host_state = oscairn_plugin::clap_sys::ext::state::clap_host_state { mark_dirty: Some(mark_dirty) };

unsafe extern "C" fn extension(_: *const clap_host, id: *const c_char) -> *const c_void {
    // SAFETY: the plugin's terminated string.
    match unsafe { CStr::from_ptr(id) } {
        x if x == sys::ids::OSCAIRN_EXT_ASSETS => std::ptr::from_ref(&ASSETS).cast(),
        x if x == c"clap.state" => std::ptr::from_ref(&STATE).cast(),
        _ => null(),
    }
}

unsafe extern "C" fn nothing(_: *const clap_host) {}

/// An instance in that host. The fields drop in order: the plugin first.
struct Hosted {
    plugin: *const clap_plugin,
    lister: Box<Lister>,
    _host: Box<clap_host>,
}

impl Drop for Hosted {
    fn drop(&mut self) {
        // SAFETY: the live plugin, inactive; its host is still there.
        unsafe { (*self.plugin).destroy.unwrap()(self.plugin) }
    }
}

impl Hosted {
    fn new(items: Vec<Item>) -> Hosted {
        let lister = Box::new(Lister { items, dirty: Cell::new(0) });
        let host = Box::new(clap_host {
            clap_version: oscairn_plugin::CLAP_VERSION,
            host_data: std::ptr::from_ref(&*lister).cast_mut().cast(),
            name: c"test".as_ptr(),
            vendor: c"".as_ptr(),
            url: c"".as_ptr(),
            version: c"0".as_ptr(),
            get_extension: Some(extension),
            request_restart: Some(nothing),
            request_process: Some(nothing),
            request_callback: Some(nothing),
        });
        // SAFETY: the plugin's entry, called as a host does.
        unsafe {
            assert!(clap_entry.init.unwrap()(c"".as_ptr()));
            let factory = clap_entry.get_factory.unwrap()(CLAP_PLUGIN_FACTORY_ID.as_ptr()).cast::<clap_plugin_factory>();
            let plugin = (*factory).create_plugin.unwrap()(factory, &*host, ID.as_ptr());
            assert!((*plugin).init.unwrap()(plugin));
            Hosted { plugin, lister, _host: host }
        }
    }

    fn table<T>(&self, id: &CStr) -> &T {
        // SAFETY: the callers name the table's own type.
        unsafe { &*(*self.plugin).get_extension.unwrap()(self.plugin, id.as_ptr()).cast::<T>() }
    }

    fn choose_as(&self, picker: &CStr, kind: &str, item: Option<&Item>) -> Result<(), String> {
        let t = self.table::<sys::oscairn_plugin_item_choice>(sys::ids::OSCAIRN_EXT_ITEM_CHOICE);
        let (kind, item) = (CString::new(kind).unwrap(), item.map(c_item));
        let mut message = [0 as c_char; 200];
        let p = item.as_ref().map_or(null(), std::ptr::from_ref);
        // SAFETY: the plugin's call, with our strings and buffer.
        unsafe {
            let ok = t.set_item.unwrap()(self.plugin, picker.as_ptr(), kind.as_ptr(), p, message.as_mut_ptr(), 200);
            ok.then_some(()).ok_or_else(|| CStr::from_ptr(message.as_ptr()).to_str().unwrap().to_owned())
        }
    }

    fn choose(&self, item: Option<&Item>) -> Result<(), String> {
        self.choose_as(&CString::new(PICKER).unwrap(), item::TYPE, item)
    }

    fn chosen(&self) -> Option<(String, String)> {
        let t = self.table::<sys::oscairn_plugin_item_choice>(sys::ids::OSCAIRN_EXT_ITEM_CHOICE);
        let (mut id, mut sha) = ([0 as c_char; 65], [0 as c_char; 65]);
        // SAFETY: the plugin's call, with two buffers of 65 bytes.
        unsafe {
            t.get_item.unwrap()(self.plugin, c"model".as_ptr(), id.as_mut_ptr(), sha.as_mut_ptr())
                .then(|| [id, sha].map(|s| CStr::from_ptr(s.as_ptr()).to_str().unwrap().to_owned()).into())
        }
    }

    fn assets(&self) -> Vec<(String, String, bool)> {
        let t = self.table::<sys::oscairn_plugin_asset_dependencies>(sys::ids::OSCAIRN_EXT_ASSET_DEPENDENCIES);
        // SAFETY: the plugin's calls and our struct.
        unsafe {
            (0..t.count.unwrap()(self.plugin))
                .map(|i| {
                    let mut r = sys::oscairn_asset_ref { library: [0; 64], path: [0; 1024], sha256: [0; 65] };
                    assert!(t.get.unwrap()(self.plugin, i, &mut r));
                    let text = |s: &[c_char]| CStr::from_ptr(s.as_ptr()).to_str().unwrap().to_owned();
                    assert_eq!(text(&r.library), "");
                    (text(&r.path), text(&r.sha256), t.optional.unwrap()(self.plugin, i))
                })
                .collect()
        }
    }

    fn save(&self) -> Vec<u8> {
        use oscairn_plugin::clap_sys::{ext::state::clap_plugin_state, stream::clap_ostream};
        unsafe extern "C" fn write(s: *const clap_ostream, p: *const c_void, n: u64) -> i64 {
            // SAFETY: our stream, its ctx our Vec, and the plugin's bytes.
            unsafe { (*(*s).ctx.cast::<Vec<u8>>()).extend_from_slice(std::slice::from_raw_parts(p.cast(), n as usize)) };
            n as i64
        }
        let mut out = Vec::new();
        let stream = clap_ostream { ctx: std::ptr::from_mut(&mut out).cast(), write: Some(write) };
        // SAFETY: the plugin's call, our stream alive through it.
        assert!(unsafe { self.table::<clap_plugin_state>(c"clap.state").save.unwrap()(self.plugin, &stream) });
        out
    }

    fn load(&self, bytes: &[u8]) -> bool {
        use oscairn_plugin::clap_sys::{ext::state::clap_plugin_state, stream::clap_istream};
        unsafe extern "C" fn read(s: *const clap_istream, p: *mut c_void, n: u64) -> i64 {
            // SAFETY: our stream, its ctx our slice, and the plugin's buffer.
            unsafe {
                let rest = &mut *(*s).ctx.cast::<&[u8]>();
                let n = rest.len().min(n as usize);
                std::ptr::copy_nonoverlapping(rest.as_ptr(), p.cast(), n);
                *rest = &rest[n..];
                n as i64
            }
        }
        let mut rest = bytes;
        let stream = clap_istream { ctx: std::ptr::from_mut(&mut rest).cast(), read: Some(read) };
        // SAFETY: as save.
        unsafe { self.table::<clap_plugin_state>(c"clap.state").load.unwrap()(self.plugin, &stream) }
    }

    fn set_type(&self, value: f64) {
        use oscairn_plugin::clap_sys::events::*;
        use oscairn_plugin::clap_sys::ext::params::clap_plugin_params;
        let event = clap_event_param_value {
            header: clap_event_header { size: size_of::<clap_event_param_value>() as u32, time: 0, space_id: 0, type_: CLAP_EVENT_PARAM_VALUE, flags: 0 },
            param_id: TYPE_PARAM,
            cookie: std::ptr::null_mut(),
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
            value,
        };
        unsafe extern "C" fn one(_: *const clap_input_events) -> u32 {
            1
        }
        unsafe extern "C" fn get(l: *const clap_input_events, _: u32) -> *const clap_event_header {
            // SAFETY: our list, its ctx the event.
            unsafe { (*l).ctx.cast() }
        }
        unsafe extern "C" fn push(_: *const clap_output_events, _: *const clap_event_header) -> bool {
            true
        }
        let list = clap_input_events { ctx: std::ptr::from_ref(&event).cast_mut().cast(), size: Some(one), get: Some(get) };
        let out = clap_output_events { ctx: std::ptr::null_mut(), try_push: Some(push) };
        // SAFETY: the plugin's call, our lists alive through it.
        unsafe { self.table::<clap_plugin_params>(c"clap.params").flush.unwrap()(self.plugin, &list, &out) }
    }

    /// Activates, plays a note for 50 blocks of 128 frames and deactivates; `meanwhile` runs after 25 of them.
    fn sound(&self, meanwhile: impl FnOnce()) -> Vec<f32> {
        use oscairn_plugin::clap_sys::{audio_buffer::clap_audio_buffer, events::*, process::clap_process};
        unsafe extern "C" fn size(l: *const clap_input_events) -> u32 {
            // SAFETY: our list: its ctx is null or the event.
            u32::from(!unsafe { (*l).ctx }.is_null())
        }
        unsafe extern "C" fn get(l: *const clap_input_events, _: u32) -> *const clap_event_header {
            // SAFETY: as size.
            unsafe { (*l).ctx.cast() }
        }
        unsafe extern "C" fn push(_: *const clap_output_events, _: *const clap_event_header) -> bool {
            true
        }
        let on = clap_event_note {
            header: clap_event_header { size: size_of::<clap_event_note>() as u32, time: 0, space_id: 0, type_: CLAP_EVENT_NOTE_ON, flags: 0 },
            note_id: -1,
            port_index: 0,
            channel: 0,
            key: 48,
            velocity: 0.8,
        };
        let mut meanwhile = Some(meanwhile);
        let mut all = Vec::new();
        // SAFETY: CLAP's order of calls on a live plugin; every pointer lives through its call.
        unsafe {
            let p = &*self.plugin;
            assert!(p.activate.unwrap()(p, 48000.0, 1, 128) && p.start_processing.unwrap()(p));
            for i in 0..50 {
                if i == 25 {
                    meanwhile.take().unwrap()();
                }
                let mut channels = [[0.0f32; 128]; 2];
                let [l, r] = &mut channels;
                let mut data = [l.as_mut_ptr(), r.as_mut_ptr()];
                let mut out = clap_audio_buffer { data32: data.as_mut_ptr(), data64: std::ptr::null_mut(), channel_count: 2, latency: 0, constant_mask: 0 };
                let ctx = if i % 25 == 0 { std::ptr::from_ref(&on).cast_mut().cast() } else { std::ptr::null_mut() };
                let in_events = clap_input_events { ctx, size: Some(size), get: Some(get) };
                let out_events = clap_output_events { ctx: std::ptr::null_mut(), try_push: Some(push) };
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
                all.extend_from_slice(&channels[0]);
            }
            p.stop_processing.unwrap()(p);
            p.deactivate.unwrap()(p);
        }
        all
    }
}

fn document(id: &str, kind: u32) -> Value {
    json!({ "format": item::TYPE, "version": 1, "info": { "id": id, "name": "Test", "fits": { "type": kind } }, "source": "modeled",
            "modes": [{ "ratio": 1, "level": 1, "decay": 1 }, { "ratio": 4.2, "level": 0.5, "decay": 0.5 }], "decay": [3, 1] })
}

/// An item on disk, in a folder of the test's own.
fn install(test: &str, id: &str, sha: char, document: &Value) -> Item {
    let folder = std::env::temp_dir().join(format!("oscairn-ep-{}-{test}", std::process::id())).join(format!("{id}{sha}.oep-model"));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("model.json");
    std::fs::write(&path, document.to_string()).unwrap();
    Item { id: id.into(), sha256: sha.to_string().repeat(64), path }
}

#[test]
fn an_item_is_chosen_played_and_saved() {
    let item = install("choice", "tubes", 'a', &document("tubes", 0));
    let named = Some(("tubes".to_owned(), "a".repeat(64)));
    let h = Hosted::new(vec![install("choice", "tubes", 'a', &document("tubes", 0))]);
    let built_in = h.sound(|| ());
    assert_eq!((h.choose(None), h.chosen()), (Ok(()), None));
    assert!(h.assets().is_empty());
    let empty = h.save();

    assert_eq!(h.choose(Some(&item)), Ok(()));
    assert_eq!((h.chosen(), h.lister.dirty.get()), (named.clone(), 2));
    assert_eq!(h.assets(), [("org.oscairn.ep.model:tubes".to_owned(), "a".repeat(64), true)]);
    let model = h.sound(|| ());
    assert_ne!(model, built_in);

    // Chosen while it plays: from the next note.
    h.choose(None).unwrap();
    let both = h.sound(|| h.choose(Some(&item)).unwrap());
    assert_eq!(both[..25 * 128], built_in[..25 * 128]);
    assert_ne!(both[25 * 128..], built_in[25 * 128..]);

    // The state names it, and another instance finds it; the built-in's state clears it again.
    let state = h.save();
    let other = Hosted::new(vec![install("choice", "tubes", 'a', &document("tubes", 0))]);
    assert!(other.load(&state));
    assert_eq!((other.chosen(), other.sound(|| ()) == model), (named, true));
    assert!(other.load(&empty));
    assert_eq!((other.chosen(), other.sound(|| ()) == built_in), (None, true));

    // With another Type its model does not fit, so the built-in of that Type plays, and the choice stays for the way back.
    h.set_type(1.0);
    let reed = Hosted::new(vec![]);
    reed.set_type(1.0);
    assert!(h.sound(|| ()) == reed.sound(|| ()));
    h.set_type(0.0);
    assert!(h.sound(|| ()) == model);
}

#[test]
fn a_refused_item_changes_nothing() {
    let h = Hosted::new(vec![]);
    let good = install("refused", "good", 'a', &document("good", 0));
    h.choose(Some(&good)).unwrap();
    let refused = |item: &Item, why: &str| {
        let e = h.choose(Some(item)).unwrap_err();
        assert!(e.contains(why), "{e:?} does not say {why:?}");
        assert_eq!(h.chosen().unwrap().0, "good");
    };
    refused(&install("refused", "reed", 'b', &document("reed", 1)), "for the Type Reed");
    refused(&install("refused", "other", 'b', &document("name", 0)), "not other");
    refused(&Item { path: "/nowhere/model.json".into(), ..install("refused", "x", 'b', &json!({})) }, "/nowhere");
    refused(&install("refused", "y", 'b', &json!({ "big": "x".repeat(70_000) })), "larger than");
    for (field, value, why) in [
        ("version", json!(2), "version 2"),
        ("format", json!("org.oscairn.organ.voicing"), "not an electric piano"),
        ("source", json!("sampled"), "must have \"notes\""),
        ("source", json!("hybrid"), "must have \"notes\""),
        ("source", json!("other"), "modeled"),
        ("modes", json!([]), "0 entries"),
        ("modes", json!([{ "ratio": 2, "level": 1, "decay": 1 }]), "the note itself"),
        ("modes", json!([{ "ratio": 1, "level": 1, "decay": 0 }]), "modes.decay"),
        ("reach", json!(1e30), "reach"),
        ("damper", json!("long"), "invalid type"),
        ("strings", json!(3), "unknown field"),
        ("cabinet", json!("marshall"), "cabinet is"),
        ("cabinet", json!({ "hpHz": 800.0, "lpHz": 600.0 }), "hpHz must be less"),
        ("cabinet", json!({ "midLoHz": 2000.0, "midHiHz": 1000.0 }), "midLoHz must be less"),
        ("cabinet", json!({ "presLoHz": 5000.0, "presHiHz": 2000.0 }), "presLoHz must be less"),
        ("cabinet", json!({ "bodyGain": 5.0 }), "cabinet.bodyGain"),
        ("tremolo", json!({ "shape": "saw" }), "tremolo.shape"),
        ("clavinet", json!({ "pickup": "XY" }), "clavinet.pickup"),
        ("clavinet", json!({ "mute": 1.5 }), "clavinet.mute"),
        ("attack", json!({ "clickLoHz": 3000, "clickHiHz": 1000 }), "clickLoHz must be less"),
        ("voicing", json!([{ "key": 60, "tune": 5.0 }, { "key": 60, "level": 1.0 }]), "duplicate key"),
        ("voicing", json!([{ "key": 128 }]), "voicing.key"),
    ] {
        let mut d = document("bad", 0);
        d[field] = value;
        refused(&install("refused", "bad", 'c', &d), why);
    }
    assert!(h.choose_as(c"voicing", item::TYPE, None).is_err() && h.choose_as(c"model", "org.oscairn.organ.voicing", None).is_err());
}

/// RFC 0052, "Which item a state gets".
#[test]
fn a_state_gets_the_same_item_then_the_same_contents_then_the_same_id() {
    let make = |id: &str, sha| install("match", id, sha, &document(id, 0));
    let h = Hosted::new(vec![]);
    h.choose(Some(&make("one", 'a'))).unwrap();
    let state = h.save();
    let gets = |items: Vec<Item>| {
        let h = Hosted::new(items);
        assert!(h.load(&state));
        let (id, sha) = h.chosen().unwrap();
        (id, sha.chars().next().unwrap(), h.sound(|| ()) == Hosted::new(vec![]).sound(|| ()))
    };
    assert_eq!(gets(vec![make("one", 'b'), make("two", 'a'), make("one", 'a')]), ("one".into(), 'a', false));
    assert_eq!(gets(vec![make("one", 'b'), make("two", 'a')]), ("two".into(), 'a', false));
    assert_eq!(gets(vec![make("two", 'c'), make("one", 'b')]), ("one".into(), 'b', false));
    // Not installed: the built-in plays, and the state goes on naming the item.
    assert_eq!(gets(vec![make("two", 'c')]), ("one".into(), 'a', true));
}

// ---- the files beside the build

fn read(path: &str) -> String {
    std::fs::read_to_string(Path::new(ROOT).join(path)).unwrap()
}

/// By the host's own reader, which is what refuses a layout at install.
#[test]
fn the_layout_passes_the_hosts_check_and_shows_every_parameter() {
    let of = |p: &Param| oscairn_layout::Param { id: p.id, name: p.name.into(), module: p.module.into(), stepped: p.is_stepped(), ..Default::default() };
    let params: Vec<_> = Ep::PARAMS.iter().map(of).collect();
    let expected: Vec<u64> = Ep::PARAMS.iter().map(|p| u64::from(p.id)).collect();
    for (file, max_w, max_h) in [("Layouts/ep.json", 960u64, 540u64), ("Layouts/ep-compact.json", 640u64, 340u64)] {
        let text = read(file);
        oscairn_layout::check(text.as_bytes(), file, &params).unwrap();
        let layout: Value = serde_json::from_str(&text).unwrap();
        assert!(layout["screen"]["min"]["width"].as_u64() <= Some(max_w) && layout["screen"]["min"]["height"].as_u64() <= Some(max_h), "{file}");
        let pages = layout["pages"].as_array().unwrap();
        let elements: Vec<&Value> = pages.iter().flat_map(|p| p["elements"].as_array().unwrap()).collect();
        let mut shown: Vec<u64> = elements.iter().filter_map(|e| e["parameter"]["id"].as_u64()).collect();
        shown.sort_unstable();
        shown.dedup();
        assert_eq!(shown, expected, "{file}: every parameter shown");
        let pickers: Vec<_> = elements.iter().filter(|e| e["element"] == "item-picker").collect();
        assert_eq!(pickers.len(), 1, "{file}");
        assert_eq!((&pickers[0]["id"], &pickers[0]["type"], &pickers[0]["maxVersion"]), (&json!(PICKER), &json!(item::TYPE), &json!(item::VERSION)));
        assert_eq!(pickers[0]["filter"], json!({ "field": "type", "param": TYPE_PARAM }));
        for w in elements.iter().filter(|e| e["element"] == "widget") {
            let src = w["source"].as_str().expect("widget source");
            let full = Path::new(ROOT).join("Layouts").join(src);
            let bytes = std::fs::metadata(&full).unwrap_or_else(|e| panic!("{full:?}: {e}")).len();
            assert!(bytes <= 16_384, "{src} is {bytes} bytes (> 16384)");
        }
    }
    for entry in std::fs::read_dir(Path::new(ROOT).join("Layouts/widgets")).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().and_then(|e| e.to_str()) == Some("slint") {
            let bytes = std::fs::metadata(&p).unwrap().len();
            assert!(bytes <= 16_384, "{p:?} is {bytes} bytes (> 16384)");
        }
    }
}

#[test]
fn the_item_type_is_the_one_the_plugin_reads() {
    let t: Value = serde_json::from_str(&read("Types/org.oscairn.ep/model.json")).unwrap();
    assert_eq!((&t["id"], &t["recognize"]["format"]), (&json!(item::TYPE), &json!(item::TYPE)));
    assert_eq!(t["folder"], "Items/org.oscairn.ep.model");
    // The host's limits on a suffix.
    assert_eq!(t["recognize"]["folder"], ".oep-model");
}

/// The example is what a reader copies: it must load.
#[test]
fn the_documented_model_loads() {
    let text = read("docs/models.md");
    let example = text.split("```json").nth(1).unwrap().split("```").next().unwrap();
    item::parse(example).unwrap();
}

#[test]
fn custom_cabinet_curve_json_and_clap_overrides_work() {
    // Valid custom numeric CabinetCurve JSON parses with exact values.
    let mut d = document("custom-cab", 0);
    d["cabinet"] = json!({
        "hpHz": 70.0,
        "lpHz": 6400.0,
        "bodyHz": 140.0,
        "bodyGain": 0.3,
        "midLoHz": 320.0,
        "midHiHz": 900.0,
        "midGain": -0.2,
        "presLoHz": 1800.0,
        "presHiHz": 4500.0,
        "presGain": 0.25
    });
    let parsed = item::parse_item(&d.to_string()).unwrap();
    assert!(parsed.model.cabinet.enabled);
    assert_eq!(parsed.model.cabinet.hp_hz, 70.0);
    assert_eq!(parsed.model.cabinet.lp_hz, 6400.0);
    assert_eq!(parsed.model.cabinet.pres_gain, 0.25);

    // CLAP param 25 (Cabinet = Direct) and param 26 (Tremolo Shape = Square) override model defaults.
    let mut h_model = harness();
    let default_audio = play(&mut h_model, &[param(15, 0.8), note()], 40);

    let mut h_direct = harness();
    let direct_audio = play(&mut h_direct, &[param(15, 0.8), param(25, 1.0), note()], 40);
    assert_ne!(direct_audio, default_audio);

    let mut h_sq = harness();
    let sq_audio = play(&mut h_sq, &[param(15, 0.8), param(26, 5.0), note()], 40);
    assert_ne!(sq_audio, default_audio);
}

/// Every saved test state under `tests/states/<version>/*.state` opens cleanly, round-trips through
/// `state.save`, and renders finite, non-silent audio. The packages repository's `state-check` uses
/// these same files against published builds.
#[test]
fn saved_test_states_open_and_sound() {
    let dir = Path::new(ROOT).join("tests/states");
    let mut count = 0usize;
    for entry in std::fs::read_dir(&dir).expect("tests/states directory") {
        let vdir = entry.unwrap().path();
        if !vdir.is_dir() {
            continue;
        }
        let mut files: Vec<PathBuf> =
            std::fs::read_dir(&vdir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().and_then(|s| s.to_str()) == Some("state")).collect();
        files.sort();
        for file in files {
            let bytes = std::fs::read(&file).unwrap();
            let mut h = harness();
            assert!(h.load(&bytes), "failed to load {}", file.display());
            let again = h.save().unwrap();
            let mut h2 = harness();
            assert!(h2.load(&again), "failed to reload saved state for {}", file.display());
            assert_eq!(h2.save().unwrap(), again, "re-saved round-trip mismatch for {}", file.display());
            let audio = play(&mut h, &[note()], 40);
            let audio2 = play(&mut h2, &[note()], 40);
            assert_eq!(audio, audio2, "audio diverged after re-save for {}", file.display());
            assert!(audio.iter().all(|x| x.is_finite()), "non-finite audio for {}", file.display());
            assert!(loud(&audio), "silent audio for {}", file.display());
            count += 1;
        }
    }
    assert!(count >= 3, "expected at least 3 saved test states, found {count}");
}

#[test]
fn midi_pitch_bend_and_sostenuto_work() {
    use std::f64::consts::TAU;
    let midi = |a, b, c| Send::Midi { time: 0, data: [a, b, c] };
    let partial = |x: &[f32], hz: f64| {
        let n = x.len() as f64;
        let (mut re, mut im) = (0.0, 0.0);
        for (i, &s) in x.iter().enumerate() {
            let i = i as f64;
            let y = f64::from(s) * (0.5 - 0.5 * (TAU * i / n).cos());
            let at = TAU * hz * i / 48000.0;
            re += y * at.cos();
            im += y * at.sin();
        }
        re.hypot(im) * 4.0 / n
    };
    let hz = |key: i16| 440.0 * 2f64.powf((f64::from(key) - 69.0) / 12.0);

    // Pitch bend: A4 (69) bent full up with default 2-semitone range -> B4 (71).
    let mut h = harness();
    play(&mut h, &[midi(0x90, 69, 100)], 40);
    let bent = play(&mut h, &[midi(0xe0, 0x7f, 0x7f)], 160);
    let tail = &bent[4800..];
    assert!(partial(tail, hz(71)) > 10.0 * partial(tail, hz(69)), "MIDI pitch bend up should reach B4");
    // CC 121 resets pitch bend back to center (A4).
    let reset = play(&mut h, &[midi(0xb0, 121, 0)], 160);
    let tail = &reset[4800..];
    assert!(partial(tail, hz(69)) > 10.0 * partial(tail, hz(71)), "CC 121 should reset pitch bend");

    // Sostenuto (CC 66): latches pre-held note 48, not post-pedal note 73 (non-harmonic with 48).
    let mut h = harness();
    play(&mut h, &[midi(0x90, 48, 100)], 40);
    play(&mut h, &[midi(0xb0, 66, 127), midi(0x80, 48, 0)], 10);
    play(&mut h, &[midi(0x90, 73, 100)], 20);
    let held = play(&mut h, &[midi(0x80, 73, 0)], 300);
    let tail = &held[held.len() - 9600..];
    assert!(partial(tail, hz(48)) > 0.01, "CC 66 should hold pre-held note 48");
    assert!(partial(tail, hz(73)) < 0.001 * partial(tail, hz(48)), "CC 66 must not latch newly struck note 73");
    assert!(!loud(&play(&mut h, &[midi(0xb0, 66, 0)], 400)[38400..]), "releasing CC 66 should let note 48 damp");
}

#[test]
fn voice_budget_extension_reports_and_caps_voices() {
    use oscairn_plugin::clap_sys::{audio_buffer::clap_audio_buffer, events::*, process::clap_process};
    let h = Hosted::new(vec![]);
    let vb = h.table::<sys::oscairn_plugin_voice_budget>(sys::ids::OSCAIRN_EXT_VOICE_BUDGET);
    // SAFETY: live plugin, called in CLAP order on this test thread.
    unsafe {
        assert!(vb.honors_volume.unwrap()(h.plugin));
        let p = &*h.plugin;
        assert!(p.activate.unwrap()(p, 48000.0, 1, 128) && p.start_processing.unwrap()(p));

        let notes_in: Vec<clap_event_note> = (0..6)
            .map(|i| clap_event_note {
                header: clap_event_header { size: size_of::<clap_event_note>() as u32, time: 0, space_id: 0, type_: CLAP_EVENT_NOTE_ON, flags: 0 },
                note_id: 100 + i,
                port_index: 0,
                channel: 0,
                key: 48 + i as i16 * 2,
                velocity: 0.8,
            })
            .collect();

        unsafe extern "C" fn size(l: *const clap_input_events) -> u32 {
            // SAFETY: ctx is null or points to Vec<clap_event_note>.
            unsafe { (*l).ctx.cast::<Vec<clap_event_note>>().as_ref().map_or(0, |v| v.len() as u32) }
        }
        unsafe extern "C" fn get(l: *const clap_input_events, i: u32) -> *const clap_event_header {
            // SAFETY: as size.
            let p = unsafe { &*(*l).ctx.cast::<Vec<clap_event_note>>() };
            std::ptr::from_ref(&p[i as usize]).cast()
        }
        unsafe extern "C" fn push(_: *const clap_output_events, _: *const clap_event_header) -> bool {
            true
        }

        let run_block = |events: Option<&Vec<clap_event_note>>| {
            let mut channels = [[0.0f32; 128]; 2];
            let [l, r] = &mut channels;
            let mut data = [l.as_mut_ptr(), r.as_mut_ptr()];
            let mut out = clap_audio_buffer { data32: data.as_mut_ptr(), data64: std::ptr::null_mut(), channel_count: 2, latency: 0, constant_mask: 0 };
            let ctx = events.map_or(std::ptr::null_mut(), |v| std::ptr::from_ref(v).cast_mut().cast());
            let in_events = clap_input_events { ctx, size: Some(size), get: Some(get) };
            let out_events = clap_output_events { ctx: std::ptr::null_mut(), try_push: Some(push) };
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
        };

        run_block(Some(&notes_in));
        let mut cost = -1.0;
        assert_eq!(vb.active_voices.unwrap()(h.plugin, &mut cost), 6);
        assert_eq!(cost, 0.0);
        let mut reported = [sys::oscairn_voice_budget_note::default(); 16];
        let n = vb.notes.unwrap()(h.plugin, reported.as_mut_ptr(), 16);
        assert_eq!(n, 6);
        assert!(reported[..6].iter().all(|v| v.voices == 1 && v.loudness > 0.0));

        // Cap to 2 voices and let excess fade out (~4 ms = 2 blocks of 128 frames at 48 kHz).
        vb.set_limits.unwrap()(h.plugin, 2, null(), 0);
        for _ in 0..8 {
            run_block(None);
        }
        assert_eq!(vb.active_voices.unwrap()(h.plugin, &mut cost), 2);
        assert_eq!(vb.notes.unwrap()(h.plugin, reported.as_mut_ptr(), 16), 2);

        p.stop_processing.unwrap()(p);
        p.deactivate.unwrap()(p);
    }
}

#[test]
#[ignore = "regenerates tests/states/0.1.0/*.state"]
fn generate_0_1_0_states() {
    let out = Path::new(ROOT).join("tests/states/0.1.0");
    std::fs::create_dir_all(&out).unwrap();
    let cases: &[(&str, &[Send])] = &[
        ("default-tine.state", &[]),
        ("reed-bark.state", &[param(TYPE_PARAM, 1.0), param(5, 0.75), param(6, 0.4), param(8, 0.3)]),
        ("clavinet-bright.state", &[param(TYPE_PARAM, 2.0), param(5, 0.8), param(6, 0.85), param(7, 0.35)]),
    ];
    for (name, events) in cases {
        let mut h = harness();
        if !events.is_empty() {
            play(&mut h, events, 1);
        }
        let bytes = h.save().unwrap();
        std::fs::write(out.join(name), bytes).unwrap();
    }
}

/// Encodes mono 48 kHz 16-bit PCM into verbatim 256-sample FLAC blocks for synthetic `.osp` test fixtures.
fn encode_verbatim_flac(pcm: &[i16]) -> (Vec<u8>, Vec<u32>) {
    use samplepack::flac;
    let mut data = Vec::new();
    let mut table = vec![0u32];
    for (idx, chunk) in pcm.chunks(256).enumerate() {
        let mut frame = vec![0xFF, 0xF8, (8 << 4) | 10, 4 << 1];
        let mut num = [0u8; 7];
        let nlen = flac::coded_number(idx as u32, &mut num);
        frame.extend_from_slice(&num[..nlen]);
        frame.push(flac::crc8(&frame));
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

fn write_synthetic_pack(path: &Path, samples: &[Vec<i16>]) -> Vec<[u8; 32]> {
    use samplepack::pack::{self, IndexEntry, RecordParams, VerifyScratch, PAGE};
    let mut file = vec![0u8; PAGE];
    pack::write_pack_header(&mut file).unwrap();
    let mut vs = VerifyScratch::new();
    let mut entries = Vec::new();
    let mut ids = Vec::new();
    for pcm in samples {
        let (frame_data, table) = encode_verbatim_flac(pcm);
        let p = RecordParams {
            channels: 1,
            rate: 48_000,
            block_size: 256,
            frames: pcm.len() as u32,
            window: 0,
            credit: "synthetic test",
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

fn write_synthetic_waveform(path: &Path, ids: &[[u8; 32]]) -> [u8; 32] {
    use samplepack::waveform::{self, KeyBank, Waveform};
    let banks = [
        KeyBank { key_lo: 21, key_hi: 108, vel_lo: 1, vel_hi: 63, root: 69, sample: 0, ..Default::default() },
        KeyBank { key_lo: 21, key_hi: 108, vel_lo: 64, vel_hi: 127, root: 69, sample: 1, ..Default::default() },
    ];
    let len = waveform::file_len(&banks, ids).unwrap();
    let mut buf = vec![0u8; len];
    waveform::build(&banks, ids, &mut buf).unwrap();
    let wf_id = Waveform::parse(&buf).unwrap().id();
    std::fs::write(path, &buf).unwrap();
    wf_id
}

#[test]
fn sampled_and_hybrid_models_load_play_report_assets_and_never_allocate_on_audio_thread() {
    let dir = std::env::temp_dir().join(format!("oscairn-ep-sampled-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sine = |hz: f64, amp: f64| -> Vec<i16> {
        (0..4096)
            .map(|i| {
                let t = i as f64 / 48_000.0;
                (amp * (-t * 2.0).exp() * (std::f64::consts::TAU * hz * t).sin() * 28_000.0) as i16
            })
            .collect()
    };
    let ids = write_synthetic_pack(&dir.join("ep.osp"), &[sine(440.0, 0.3), sine(440.0, 0.85)]);
    let wf_id = write_synthetic_waveform(&dir.join("notes.owf"), &ids);
    let wf_hex: String = wf_id.iter().map(|b| format!("{b:02x}")).collect();

    for source in ["sampled", "hybrid"] {
        let model_id = format!("com.example.ep.{source}");
        let doc_path = dir.join(format!("{source}.json"));
        let doc = json!({
            "format": item::TYPE,
            "version": 1,
            "info": { "id": model_id, "name": source, "fits": { "type": 0 } },
            "source": source,
            "notes": { "waveform": "notes.owf", "level": 0.9 }
        });
        std::fs::write(&doc_path, doc.to_string()).unwrap();
        let it = Item { id: model_id.clone(), sha256: "d".repeat(64), path: doc_path };

        let h = Hosted::new(vec![]);
        h.choose(Some(&it)).unwrap();

        // Asset dependencies include the model item, the waveform, and both samples.
        let deps = h.assets();
        assert!(deps.iter().any(|(p, _, _)| p == &format!("{}:{model_id}", item::TYPE)));
        assert!(deps.iter().any(|(p, _, _)| p == &format!("waveform:{wf_hex}")));
        assert_eq!(deps.iter().filter(|(p, _, _)| p.starts_with("sample:")).count(), 2);

        // Memory reports non-zero asset_bytes for loaded PCM.
        let mem_ext = h.table::<sys::oscairn_plugin_memory>(sys::ids::OSCAIRN_EXT_MEMORY);
        // SAFETY: live plugin and valid memory struct.
        let mem = unsafe {
            let mut info = sys::oscairn_memory_t::default();
            assert!(mem_ext.estimate.unwrap()(h.plugin, 48_000.0, 128, &mut info));
            info
        };
        assert!(mem.asset_bytes > 0, "{source}: expected asset_bytes > 0");

        // Sound renders finite, non-silent audio.
        let audio = h.sound(|| ());
        assert!(audio.iter().all(|x| x.is_finite()) && loud(&audio), "{source}: expected audible output");

        // Switching back to built-in works cleanly.
        h.choose(None).unwrap();
        assert_eq!(h.chosen(), None);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn polyphony_256_voices_memory_and_voice_budget() {
    use oscairn_plugin::clap_sys::{audio_buffer::clap_audio_buffer, events::*, process::clap_process};
    let h = Hosted::new(vec![]);
    let mem_ext = h.table::<sys::oscairn_plugin_memory>(sys::ids::OSCAIRN_EXT_MEMORY);
    let vb = h.table::<sys::oscairn_plugin_voice_budget>(sys::ids::OSCAIRN_EXT_VOICE_BUDGET);
    // SAFETY: live plugin, called in CLAP order on this test thread.
    unsafe {
        let mut mem = sys::oscairn_memory_t::default();
        assert!(mem_ext.estimate.unwrap()(h.plugin, 48_000.0, 128, &mut mem));
        assert_eq!(mem.context_bytes, oscairn_ep_core::Engine::BYTES as u64);

        let p = &*h.plugin;
        assert!(p.activate.unwrap()(p, 48000.0, 1, 128) && p.start_processing.unwrap()(p));

        let notes_in: Vec<clap_event_note> = (0..260)
            .map(|i| clap_event_note {
                header: clap_event_header { size: size_of::<clap_event_note>() as u32, time: 0, space_id: 0, type_: CLAP_EVENT_NOTE_ON, flags: 0 },
                note_id: 1000 + i,
                port_index: 0,
                channel: (i / 128) as i16,
                key: (i % 128) as i16,
                velocity: 0.75,
            })
            .collect();

        unsafe extern "C" fn size(l: *const clap_input_events) -> u32 {
            // SAFETY: ctx is null or points to Vec<clap_event_note>.
            unsafe { (*l).ctx.cast::<Vec<clap_event_note>>().as_ref().map_or(0, |v| v.len() as u32) }
        }
        unsafe extern "C" fn get(l: *const clap_input_events, i: u32) -> *const clap_event_header {
            // SAFETY: as size.
            let p = unsafe { &*(*l).ctx.cast::<Vec<clap_event_note>>() };
            std::ptr::from_ref(&p[i as usize]).cast()
        }
        unsafe extern "C" fn push(_: *const clap_output_events, _: *const clap_event_header) -> bool {
            true
        }

        let run_block = |events: Option<&Vec<clap_event_note>>| {
            let mut channels = [[0.0f32; 128]; 2];
            let [l, r] = &mut channels;
            let mut data = [l.as_mut_ptr(), r.as_mut_ptr()];
            let mut out = clap_audio_buffer { data32: data.as_mut_ptr(), data64: std::ptr::null_mut(), channel_count: 2, latency: 0, constant_mask: 0 };
            let ctx = events.map_or(std::ptr::null_mut(), |v| std::ptr::from_ref(v).cast_mut().cast());
            let in_events = clap_input_events { ctx, size: Some(size), get: Some(get) };
            let out_events = clap_output_events { ctx: std::ptr::null_mut(), try_push: Some(push) };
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
        };

        run_block(Some(&notes_in));
        for _ in 0..8 {
            run_block(None);
        }
        let mut cost = -1.0;
        assert_eq!(vb.active_voices.unwrap()(h.plugin, &mut cost), 256);
        let mut reported = [sys::oscairn_voice_budget_note::default(); 256];
        assert_eq!(vb.notes.unwrap()(h.plugin, reported.as_mut_ptr(), 256), 256);

        // Voice-budget cap brings 256 voices down cleanly (e.g. FANTOM-0 CPU budget).
        vb.set_limits.unwrap()(h.plugin, 32, null(), 0);
        for _ in 0..8 {
            run_block(None);
        }
        assert_eq!(vb.active_voices.unwrap()(h.plugin, &mut cost), 32);

        p.stop_processing.unwrap()(p);
        p.deactivate.unwrap()(p);
    }
}

/// Encodes mono 48 kHz 16-bit PCM into constant 1024-sample FLAC blocks (14 bytes/block -> >128 MiB decoded in <1 MiB).
fn encode_constant_flac(blocks: u32, value: i16) -> (Vec<u8>, Vec<u32>) {
    use samplepack::flac;
    let mut data = Vec::with_capacity(blocks as usize * 14);
    let mut table = Vec::with_capacity(blocks as usize + 1);
    table.push(0u32);
    for idx in 0..blocks {
        // Block size code 10 = 1024 samples; sample rate code 10 = 48 kHz; mono (0), 16-bit (4 << 1).
        let mut frame = vec![0xFF, 0xF8, (10 << 4) | 10, 4 << 1];
        let mut num = [0u8; 7];
        let nlen = flac::coded_number(idx, &mut num);
        frame.extend_from_slice(&num[..nlen]);
        frame.push(flac::crc8(&frame));
        // Subframe header 0x00 = constant subframe, followed by one 16-bit big-endian sample.
        frame.push(0x00);
        frame.extend_from_slice(&value.to_be_bytes());
        let crc = flac::crc16(&frame);
        frame.extend_from_slice(&crc.to_be_bytes());
        data.extend_from_slice(&frame);
        table.push(data.len() as u32);
    }
    (data, table)
}

struct NoHostResolver;
impl item::SampleResolver for NoHostResolver {
    fn resolve_waveform(&self, _hex_id: &str) -> Option<PathBuf> {
        None
    }
    fn resolve_sample(&self, _hex_id: &str, _raw_id: &[u8; 32]) -> Result<Option<oscairn_sample_io::Found>, String> {
        Ok(None)
    }
}

#[test]
fn streaming_large_ep_model_over_128_mib_loads_reports_memory_and_zero_allocs_on_audio_thread() {
    use oscairn_plugin::clap_sys::{audio_buffer::clap_audio_buffer, events::*, process::clap_process};
    use samplepack::pack::{self, IndexEntry, RecordParams, VerifyScratch, PAGE};
    use samplepack::waveform::{self, KeyBank};

    let dir = std::env::temp_dir().join(format!("oscairn-ep-large-stream-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // 4 samples x 18,432 blocks of 1024 frames = 75,497,472 frames (~144 MiB decoded PCM, well over the old 128 MiB cap).
    let blocks_per_sample = 18_432u32;
    let frames_per_sample = blocks_per_sample * 1024;
    let mut pack_bytes = vec![0u8; PAGE];
    pack::write_pack_header(&mut pack_bytes).unwrap();
    let mut vs = VerifyScratch::new();
    let mut entries = Vec::new();
    let mut ids = Vec::new();
    for s in 0..4u32 {
        let (frame_data, table) = encode_constant_flac(blocks_per_sample, 4000 + (s as i16) * 1000);
        let p = RecordParams {
            channels: 1,
            rate: 48_000,
            block_size: 1024,
            frames: frames_per_sample,
            window: 0,
            credit: "large stream test",
            frame_data: &frame_data,
            table: &table,
        };
        let len = pack::record_len(&p).unwrap();
        let offset = pack_bytes.len() as u64;
        let mut rec = vec![0u8; len];
        let info = pack::write_record(&p, &mut vs, &mut rec).unwrap();
        pack_bytes.extend_from_slice(&rec);
        entries.push(IndexEntry { id: info.id, offset, length: len as u64, preload: u64::from(info.head_len) + u64::from(info.window_bytes) });
        ids.push(info.id);
    }
    let tlen = pack::trailer_len(entries.len()).unwrap();
    let toff = pack_bytes.len() as u64;
    let mut trailer = vec![0u8; tlen];
    pack::write_trailer(&entries, toff, &mut trailer).unwrap();
    pack_bytes.extend_from_slice(&trailer);
    std::fs::write(dir.join("large.osp"), &pack_bytes).unwrap();

    let banks = [
        KeyBank { key_lo: 21, key_hi: 44, vel_lo: 1, vel_hi: 127, root: 36, sample: 0, ..Default::default() },
        KeyBank { key_lo: 45, key_hi: 64, vel_lo: 1, vel_hi: 127, root: 60, sample: 1, ..Default::default() },
        KeyBank { key_lo: 65, key_hi: 84, vel_lo: 1, vel_hi: 127, root: 72, sample: 2, ..Default::default() },
        KeyBank { key_lo: 85, key_hi: 108, vel_lo: 1, vel_hi: 127, root: 96, sample: 3, ..Default::default() },
    ];
    let wf_len = waveform::file_len(&banks, &ids).unwrap();
    let mut wf_buf = vec![0u8; wf_len];
    waveform::build(&banks, &ids, &mut wf_buf).unwrap();
    std::fs::write(dir.join("large.owf"), &wf_buf).unwrap();

    let model_id = "com.example.ep.large-sampled".to_owned();
    let doc_path = dir.join("large.json");
    let doc = json!({
        "format": item::TYPE,
        "version": 1,
        "info": { "id": model_id, "name": "Large Sampled EP", "fits": { "type": 0 } },
        "source": "sampled",
        "notes": { "waveform": "large.owf", "level": 1.0 }
    });
    std::fs::write(&doc_path, doc.to_string()).unwrap();

    // Direct load: succeeds past 128 MiB, streams tails, and keeps only ~250 ms attack heads in RAM (< 1 MiB).
    let (loaded, _deps) = item::load(&doc_path, &model_id, &NoHostResolver).expect(">128 MiB model must load");
    assert!(loaded.streams(), ">128 MiB model must enable disk streaming");
    assert!(loaded.sample_bytes() < (1 << 20), "preloaded heads must be < 1 MiB, got {}", loaded.sample_bytes());

    // Through CLAP: memory reports preloaded heads + stream pool, and audio thread never allocates/deallocates.
    let it = Item { id: model_id, sha256: "e".repeat(64), path: doc_path };
    let h = Hosted::new(vec![]);
    h.choose(Some(&it)).unwrap();

    let mem_ext = h.table::<sys::oscairn_plugin_memory>(sys::ids::OSCAIRN_EXT_MEMORY);
    // SAFETY: live plugin and valid memory struct.
    let mem = unsafe {
        let mut info = sys::oscairn_memory_t::default();
        assert!(mem_ext.estimate.unwrap()(h.plugin, 48_000.0, 128, &mut info));
        info
    };
    let expected_rings = oscairn_sample_io::stream_ring_cap(oscairn_ep::DEFAULT_STREAM_RINGS);
    let expected_pool = oscairn_sample_playback::stream::pool_bytes_for(expected_rings) as u64;
    assert_eq!(mem.context_bytes, oscairn_ep_core::Engine::BYTES as u64 + expected_pool);
    assert!(mem.asset_bytes > 0 && mem.asset_bytes < (1 << 20));

    // SAFETY: live plugin, called in CLAP order on this test thread.
    unsafe {
        let p = &*h.plugin;
        assert!(p.activate.unwrap()(p, 48_000.0, 1, 128) && p.start_processing.unwrap()(p));

        let note_on = clap_event_note {
            header: clap_event_header { size: size_of::<clap_event_note>() as u32, time: 0, space_id: 0, type_: CLAP_EVENT_NOTE_ON, flags: 0 },
            note_id: 1,
            port_index: 0,
            channel: 0,
            key: 60,
            velocity: 0.9,
        };
        unsafe extern "C" fn size(l: *const clap_input_events) -> u32 {
            // SAFETY: `l` is our valid `clap_input_events` struct for the duration of `process`.
            if unsafe { (*l).ctx }.is_null() {
                0
            } else {
                1
            }
        }
        unsafe extern "C" fn get(l: *const clap_input_events, _: u32) -> *const clap_event_header {
            // SAFETY: `l` is our valid `clap_input_events` whose `ctx` points to `note_on`.
            unsafe { (*l).ctx }.cast()
        }
        unsafe extern "C" fn push(_: *const clap_output_events, _: *const clap_event_header) -> bool {
            true
        }

        let mut channels = [[0.0f32; 128]; 2];
        let before = CALLS.get();
        for block in 0..160 {
            let [l, r] = &mut channels;
            let mut data = [l.as_mut_ptr(), r.as_mut_ptr()];
            let mut out = clap_audio_buffer { data32: data.as_mut_ptr(), data64: std::ptr::null_mut(), channel_count: 2, latency: 0, constant_mask: 0 };
            let ctx = if block == 0 { std::ptr::from_ref(&note_on).cast_mut().cast() } else { std::ptr::null_mut() };
            let in_events = clap_input_events { ctx, size: Some(size), get: Some(get) };
            let out_events = clap_output_events { ctx: std::ptr::null_mut(), try_push: Some(push) };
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
            assert!(channels[0].iter().all(|x| x.is_finite()));
        }
        assert_eq!(CALLS.get(), before, "streaming audio thread must never allocate or free");

        p.stop_processing.unwrap()(p);
        p.deactivate.unwrap()(p);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn streamed_vs_ram_item_load_equivalence_and_short_sample_fast_path() {
    use oscairn_ep_core::{Engine, Kind, Note, Settings};
    use oscairn_sample_io::Streamer;
    use samplepack::waveform::{self, KeyBank};

    let dir = std::env::temp_dir().join(format!("oscairn-ep-stream-equiv-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // Sample 0: short (4096 frames < 250 ms = 12000 frames) -> must stay 100% RAM-resident even in streaming mode.
    // Sample 1: long (32768 frames > 250 ms) -> streams when over threshold, RAM-resident when under threshold.
    let make_tone = |frames: usize, hz: f64| -> Vec<i16> {
        (0..frames)
            .map(|i| {
                let t = i as f64 / 48_000.0;
                ((-t * 1.2).exp() * (std::f64::consts::TAU * hz * t).sin() * 26_000.0) as i16
            })
            .collect()
    };
    let ids = write_synthetic_pack(&dir.join("ep.osp"), &[make_tone(4_096, 523.25), make_tone(32_768, 440.0)]);
    let banks = [
        KeyBank { key_lo: 21, key_hi: 59, vel_lo: 1, vel_hi: 127, root: 48, sample: 0, ..Default::default() },
        KeyBank { key_lo: 60, key_hi: 108, vel_lo: 1, vel_hi: 127, root: 69, sample: 1, ..Default::default() },
    ];
    let wf_len = waveform::file_len(&banks, &ids).unwrap();
    let mut wf_buf = vec![0u8; wf_len];
    waveform::build(&banks, &ids, &mut wf_buf).unwrap();
    std::fs::write(dir.join("notes.owf"), &wf_buf).unwrap();

    let model_id = "com.example.ep.equiv".to_owned();
    let doc_path = dir.join("equiv.json");
    let doc = json!({
        "format": item::TYPE,
        "version": 1,
        "info": { "id": model_id, "name": "Equiv", "fits": { "type": 0 } },
        "source": "sampled",
        "notes": { "waveform": "notes.owf", "level": 1.0 }
    });
    std::fs::write(&doc_path, doc.to_string()).unwrap();

    // Pure per-sample streaming: `item::load` automatically streams Sample 1 (> 250 ms) regardless of total bank size,
    // while keeping Sample 0 (<= 250 ms) 100% RAM-resident.
    let (stream_model, _) = item::load(&doc_path, &model_id, &NoHostResolver).unwrap();
    assert!(stream_model.streams());
    let bank = stream_model.samples.as_ref().unwrap();
    assert!(!bank.samples[0].streams(), "short sample (<=250 ms) must stay 100% RAM-resident");
    assert_eq!(bank.samples[0].head(), bank.samples[0].frames());
    assert!(bank.samples[1].streams(), "long sample (>250 ms) must stream automatically");
    assert_eq!(bank.samples[1].head(), 12_000, "48 kHz attack preload window must be 250 ms (12000 frames)");

    // `item::load_whole` decodes everything into RAM for bit-exact equivalence verification.
    let (ram_model, _) = item::load_whole(&doc_path, &model_id, &NoHostResolver).unwrap();
    assert!(!ram_model.streams());

    // Render key 69 (long sample) both RAM-resident and streamed via real `Streamer` in offline mode -> bit-exact!
    let render_key = |model: oscairn_ep_core::LoadedModel, key: i16| {
        let (streamer, streams) = Streamer::with_capacity(oscairn_ep::DEFAULT_STREAM_RINGS).unwrap();
        streams.offline_switch().set(true);
        let mut engine = Engine::new(48_000.0, Settings { kind: Kind::Tine, noise: 0.0, ..Settings::default() });
        engine.set_streams(Some(Box::new(streams)));
        engine.set_loaded_model(Some(Box::new(model)));
        engine.note_on(Note { id: 1, port: 0, channel: 0, key }, 0.9, |_| ());
        let mut woke = engine.take_stream_wake();
        if woke {
            streamer.wake();
        }
        let streaming_voices = engine.streaming_voices();
        let (mut l, mut r) = (vec![0.0f32; 24_000], vec![0.0f32; 24_000]);
        for (lc, rc) in l.chunks_mut(128).zip(r.chunks_mut(128)) {
            engine.render(lc, rc, |_| ());
            if engine.take_stream_wake() {
                woke = true;
                streamer.wake();
            }
        }
        (l, r, woke, streaming_voices, engine.stream_underruns())
    };

    // Short sample in streaming model never wakes the streamer and holds 0 stream rings.
    let (_, _, short_woke, short_rings, short_underruns) = render_key(stream_model.clone(), 48);
    assert!(!short_woke, "short sample must never wake disk thread");
    assert_eq!(short_rings, 0, "short sample must not occupy a stream ring");
    assert_eq!(short_underruns, 0);

    // Long sample produces bit-exact identical stereo output whether RAM-resident or streamed via `Streamer`!
    let (ram_l, ram_r, ram_woke, ram_rings, ram_underruns) = render_key(ram_model, 69);
    let (str_l, str_r, str_woke, str_rings, str_underruns) = render_key(stream_model, 69);
    assert!(!ram_woke);
    assert_eq!(ram_rings, 0);
    assert_eq!(ram_underruns, 0);
    assert!(str_woke);
    assert_eq!(str_rings, 1);
    assert_eq!(str_underruns, 0);
    assert_eq!(ram_l, str_l, "streamed left channel must match RAM bit-for-bit");
    assert_eq!(ram_r, str_r, "streamed right channel must match RAM bit-for-bit");
    assert!(loud(&str_l[14_000..]), "streamed sustain tail past 250 ms head must be audible");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn short_only_hybrid_bank_stays_ram_resident_with_zero_streamer() {
    use oscairn_ep_core::{Engine, Kind, Note, Settings};
    use samplepack::waveform::{self, KeyBank};

    let dir = std::env::temp_dir().join(format!("oscairn-ep-short-only-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // All onset samples <= 250 ms (12,000 frames at 48 kHz): must stay 100% RAM-resident with zero Streamer.
    let make_onset = |frames: usize, hz: f64| -> Vec<i16> {
        (0..frames)
            .map(|i| {
                let t = i as f64 / 48_000.0;
                ((-t * 18.0).exp() * (std::f64::consts::TAU * hz * t).sin() * 24_000.0) as i16
            })
            .collect()
    };
    let ids = write_synthetic_pack(&dir.join("onsets.osp"), &[make_onset(4_096, 261.63), make_onset(11_776, 523.25)]);
    let banks = [
        KeyBank { key_lo: 21, key_hi: 60, vel_lo: 1, vel_hi: 127, root: 48, sample: 0, ..Default::default() },
        KeyBank { key_lo: 61, key_hi: 108, vel_lo: 1, vel_hi: 127, root: 72, sample: 1, ..Default::default() },
    ];
    let wf_len = waveform::file_len(&banks, &ids).unwrap();
    let mut wf_buf = vec![0u8; wf_len];
    waveform::build(&banks, &ids, &mut wf_buf).unwrap();
    std::fs::write(dir.join("onsets.owf"), &wf_buf).unwrap();

    let model_id = "com.example.ep.hybrid-short".to_owned();
    let doc_path = dir.join("hybrid-short.json");
    let doc = json!({
        "format": item::TYPE,
        "version": 1,
        "info": { "id": model_id, "name": "Hybrid Short", "fits": { "type": 0 } },
        "source": "hybrid",
        "notes": { "waveform": "onsets.owf", "level": 1.0 }
    });
    std::fs::write(&doc_path, doc.to_string()).unwrap();

    let (model, _) = item::load(&doc_path, &model_id, &NoHostResolver).unwrap();
    assert!(!model.streams(), "bank with all samples <= preload_frames must not require a Streamer");
    let bank = model.samples.as_ref().unwrap();
    assert!(bank.samples.iter().all(|v| !v.streams() && v.head() == v.frames()));

    // Plays cleanly on Engine with `streams = None` (zero Streamer creation).
    let mut engine = Engine::new(48_000.0, Settings { kind: Kind::Tine, noise: 0.0, ..Settings::default() });
    engine.set_loaded_model(Some(Box::new(model)));
    engine.note_on(Note { id: 1, port: 0, channel: 0, key: 60 }, 0.85, |_| ());
    engine.note_on(Note { id: 2, port: 0, channel: 0, key: 72 }, 0.85, |_| ());
    assert_eq!(engine.streaming_voices(), 0);
    let (mut l, mut r) = (vec![0.0f32; 8_192], vec![0.0f32; 8_192]);
    engine.render(&mut l, &mut r, |_| ());
    assert!(loud(&l));
    assert_eq!(engine.stream_underruns(), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn high_polyphony_sustain_streaming_64_voices() {
    use oscairn_ep_core::{Engine, Kind, Note, Settings};
    use oscairn_sample_io::Streamer;
    use samplepack::waveform::{self, KeyBank};

    let dir = std::env::temp_dir().join(format!("oscairn-ep-poly64-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // 8 distinct ~1.024 s (49,152 frames = 192*256 > 12,000 preload) samples spread across the keyboard.
    let pcm_samples: Vec<Vec<i16>> = (0..8)
        .map(|k| {
            let hz = 110.0 * 2.0f64.powf(k as f64 * 0.5);
            (0..49_152)
                .map(|i| {
                    let t = i as f64 / 48_000.0;
                    ((-t * 0.8).exp() * (std::f64::consts::TAU * hz * t).sin() * 20_000.0) as i16
                })
                .collect()
        })
        .collect();
    let ids = write_synthetic_pack(&dir.join("poly64.osp"), &pcm_samples);
    let banks: Vec<KeyBank> = (0..8)
        .map(|k| KeyBank {
            key_lo: 21 + k as u8 * 11,
            key_hi: (31 + k as u8 * 11).min(108),
            vel_lo: 1,
            vel_hi: 127,
            root: 26 + k as u8 * 11,
            sample: k as u16,
            ..Default::default()
        })
        .collect();
    let wf_len = waveform::file_len(&banks, &ids).unwrap();
    let mut wf_buf = vec![0u8; wf_len];
    waveform::build(&banks, &ids, &mut wf_buf).unwrap();
    std::fs::write(dir.join("poly64.owf"), &wf_buf).unwrap();

    let model_id = "com.example.ep.poly64".to_owned();
    let doc_path = dir.join("poly64.json");
    let doc = json!({
        "format": item::TYPE,
        "version": 1,
        "info": { "id": model_id, "name": "Poly64", "fits": { "type": 0 } },
        "source": "sampled",
        "notes": { "waveform": "poly64.owf", "level": 1.0 }
    });
    std::fs::write(&doc_path, doc.to_string()).unwrap();

    let (model, _) = item::load(&doc_path, &model_id, &NoHostResolver).unwrap();
    assert!(model.streams());

    let (streamer, streams) = Streamer::with_capacity(oscairn_ep::DEFAULT_STREAM_RINGS).unwrap();
    // Offline mode ensures deterministic zero-underrun behavior even on heavily loaded CI runners.
    streams.offline_switch().set(true);
    let mut engine = Engine::new(48_000.0, Settings { kind: Kind::Tine, noise: 0.0, polyphony: 64, ..Settings::default() });
    engine.set_streams(Some(Box::new(streams)));
    engine.set_loaded_model(Some(Box::new(model)));
    engine.pedal(1.0);

    // Strike 64 distinct keys with sustain pedal down, then release keys (pedal holds all 64).
    for i in 0..64i32 {
        let key = 24 + i as i16;
        engine.note_on(Note { id: i + 1, port: 0, channel: 0, key }, 0.75, |_| ());
        engine.note_off(Note { id: i + 1, port: 0, channel: 0, key }, 0.5);
    }
    if engine.take_stream_wake() {
        streamer.wake();
    }
    assert_eq!(engine.streaming_voices(), 64, "all 64 voices must hold active stream rings");

    // Render 0.6 s (28,800 frames > 250 ms preload window) in 128-frame blocks.
    let mut ended = 0usize;
    let mut l = [0.0f32; 128];
    let mut r = [0.0f32; 128];
    let mut tail_rms_sum = 0.0f64;
    for blk in 0..(28_800 / 128) {
        engine.render(&mut l, &mut r, |_| ended += 1);
        if engine.take_stream_wake() {
            streamer.wake();
        }
        assert!(l.iter().all(|s| s.is_finite()) && r.iter().all(|s| s.is_finite()));
        if blk >= 120 {
            tail_rms_sum += l.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>();
        }
    }
    assert_eq!(engine.stream_underruns(), 0, "64 simultaneous streaming voices must have 0 underruns");
    assert_eq!(ended, 0, "no sustained voice should drop prematurely");
    assert_eq!(engine.streaming_voices(), 64, "all 64 voices must remain actively streaming past 250 ms");
    assert!(tail_rms_sum > 0.1, "streamed sustain tail past 250 ms must be strongly audible");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn item_choice_rejects_null_plugin_pointer() {
    let h = Hosted::new(Vec::new());
    let t = h.table::<sys::oscairn_plugin_item_choice>(sys::ids::OSCAIRN_EXT_ITEM_CHOICE);
    let mut message = [0 as c_char; 64];
    let (mut id, mut sha) = ([0 as c_char; 65], [0 as c_char; 65]);
    // SAFETY: null plugin pointer must be rejected cleanly without dereferencing.
    unsafe {
        assert!(!t.set_item.unwrap()(null(), c"model".as_ptr(), CString::new(item::TYPE).unwrap().as_ptr(), null(), message.as_mut_ptr(), 64));
        assert!(!t.get_item.unwrap()(null(), c"model".as_ptr(), id.as_mut_ptr(), sha.as_mut_ptr()));
    }
}
