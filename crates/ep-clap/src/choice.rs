// SPDX-License-Identifier: AGPL-3.0-or-later
//! The chosen model: the host's item picker (`oscairn.item-choice/draft-1`), the installed items a saved state is
//! matched with (`oscairn.assets/draft-5`), and lock-free, allocation-free handoff from the main thread to the audio
//! thread and back.
//!
//! The SDK has no hook for `oscairn.item-choice` or the host's item list, so each plugin instance it creates is given
//! to the host as a copy of its `clap_plugin` with two functions replaced. The SDK finds an instance by `plugin_data`,
//! which the copy keeps, so every other call reaches it unchanged.

use crate::item::{self, AssetDep, SampleResolver};
use crate::{DEFAULT_STREAM_RINGS, TYPE_PARAM};
use oscairn_ep_core::LoadedModel;
use oscairn_plugin::clap_sys::ext::log::{clap_host_log, CLAP_EXT_LOG, CLAP_LOG_WARNING};
use oscairn_plugin::clap_sys::ext::params::{clap_plugin_params, CLAP_EXT_PARAMS};
use oscairn_plugin::clap_sys::ext::state::{clap_host_state, CLAP_EXT_STATE};
use oscairn_plugin::clap_sys::host::clap_host;
use oscairn_plugin::clap_sys::plugin::clap_plugin;
use oscairn_plugin::sys;
use oscairn_sample_io::{stream_ring_cap, Found, Streamer};
use oscairn_sample_playback::Streams;
use std::cell::Cell;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, PoisonError};

/// The `item-picker`'s id in the layout: part of the saved state, permanent.
pub const PICKER: &str = "model";

/// An item as a state names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub sha256: String,
}

/// The picker's choice. An item without a model is one that is not installed: the built-in plays, and the state goes
/// on naming the item.
#[derive(Default)]
struct Choice {
    item: Option<Item>,
    model: Option<LoadedModel>,
    deps: Vec<AssetDep>,
}

/// Sentinel pointer meaning "revert to built-in model" (distinct from null = "no pending change").
static REVERT_SENTINEL: u8 = 0;

fn revert_ptr() -> *mut LoadedModel {
    std::ptr::from_ref(&REVERT_SENTINEL).cast_mut().cast()
}

/// What an instance's two threads and its `clap_plugin` share.
pub struct Shared {
    host: *const clap_host,
    choice: Mutex<Choice>,
    /// Next model for the audio thread to take: null = none, `revert_ptr()` = built-in, else `Box<LoadedModel>`.
    next: AtomicPtr<LoadedModel>,
    /// Replaced model returned by the audio thread for the main thread to drop.
    old: AtomicPtr<LoadedModel>,
    /// Provisioned stream ring pool capacity for the active engine (0 when not streaming).
    stream_rings: AtomicUsize,
    /// Newly created `Streamer` waiting for the audio thread to take (zero alloc/dealloc on audio thread).
    pending_streamer: AtomicPtr<Streamer>,
    /// Newly created `Streams` pool waiting for the audio thread to take.
    pending_streams: AtomicPtr<Streams>,
}

// SAFETY: `host` is only used by the methods marked main-thread; the rest is a mutex and atomics owning heap boxes.
unsafe impl Send for Shared {}
// SAFETY: as Send.
unsafe impl Sync for Shared {}

thread_local! {
    /// The instance being initialized on this thread, for `Plugin::new`, which the SDK calls without it.
    static STARTING: Cell<*const Arc<Shared>> = const { Cell::new(null()) };
}

fn free_model(p: *mut LoadedModel) {
    if !p.is_null() && p != revert_ptr() {
        // SAFETY: created via `Box::into_raw` and uniquely taken by atomic swap.
        drop(unsafe { Box::from_raw(p) });
    }
}

fn free_boxed<T>(p: *mut T) {
    if !p.is_null() {
        // SAFETY: created via `Box::into_raw` and uniquely taken by atomic swap.
        drop(unsafe { Box::from_raw(p) });
    }
}

impl Shared {
    /// What `Plugin::new` shares with the `clap_plugin` it is made for.
    pub fn starting() -> Arc<Shared> {
        // SAFETY: null, or set by `init` for the length of its call, on this thread.
        let shared = unsafe { STARTING.get().as_ref() };
        shared.cloned().unwrap_or_else(|| Arc::new(Shared::new(null())))
    }

    fn new(host: *const clap_host) -> Shared {
        Shared {
            host,
            choice: Mutex::default(),
            next: AtomicPtr::new(null_mut()),
            old: AtomicPtr::new(null_mut()),
            stream_rings: AtomicUsize::new(0),
            pending_streamer: AtomicPtr::new(null_mut()),
            pending_streams: AtomicPtr::new(null_mut()),
        }
    }

    /// [main-thread] Provisions a `(Streamer, Streams)` pair if not already active for this instance.
    fn ensure_streamer(&self) {
        if self.stream_rings.load(Acquire) > 0 {
            return;
        }
        let rings = stream_ring_cap(DEFAULT_STREAM_RINGS);
        match Streamer::with_capacity(rings) {
            Ok((streamer, streams)) => {
                let cap = streams.capacity();
                free_boxed(self.pending_streams.swap(Box::into_raw(Box::new(streams)), AcqRel));
                free_boxed(self.pending_streamer.swap(Box::into_raw(Box::new(streamer)), AcqRel));
                self.stream_rings.store(cap, Release);
            }
            Err(e) => self.warn(&format!("cannot start sample streaming I/O thread: {e}")),
        }
    }

    fn put(&self, choice: Choice) {
        if choice.model.as_ref().is_some_and(LoadedModel::streams) {
            self.ensure_streamer();
        }
        let next = match choice.model.clone() {
            Some(m) => Box::into_raw(Box::new(m)),
            None => revert_ptr(),
        };
        *self.choice.lock().unwrap_or_else(PoisonError::into_inner) = choice;
        free_model(self.next.swap(next, AcqRel));
        self.collect();
    }

    /// [audio-thread] Takes a newly provisioned `(Streamer, Streams)` pair without locking, allocating, or freeing.
    pub fn take_streaming(&self) -> Option<(Box<Streamer>, Box<Streams>)> {
        let streamer = self.pending_streamer.swap(null_mut(), AcqRel);
        if streamer.is_null() {
            return None;
        }
        let streams = self.pending_streams.swap(null_mut(), AcqRel);
        debug_assert!(!streams.is_null());
        // SAFETY: both pointers were created via `Box::into_raw` in `ensure_streamer` and uniquely taken here.
        Some((unsafe { Box::from_raw(streamer) }, unsafe { Box::from_raw(streams) }))
    }

    /// [main-thread] Records the provisioned ring pool capacity when `Ep::activate` creates its own `(Streamer, Streams)`.
    pub fn mark_streaming(&self, rings: usize) {
        self.stream_rings.store(rings, Release);
    }

    /// [main-thread] Clears any unconsumed pending streaming handles on `Ep::deactivate`.
    pub fn reset_streaming(&self) {
        self.stream_rings.store(0, Release);
        free_boxed(self.pending_streams.swap(null_mut(), AcqRel));
        free_boxed(self.pending_streamer.swap(null_mut(), AcqRel));
    }

    /// Number of streaming rings active or required by the currently loaded model (0 for RAM-resident models).
    pub fn stream_rings(&self) -> usize {
        let active = self.stream_rings.load(Acquire);
        if active > 0 {
            return active;
        }
        if self.choice.lock().unwrap_or_else(PoisonError::into_inner).model.as_ref().is_some_and(LoadedModel::streams) {
            stream_ring_cap(DEFAULT_STREAM_RINGS)
        } else {
            0
        }
    }

    /// [audio-thread] Takes the next pending model without locking, allocating, or freeing.
    pub fn take(&self) -> Option<Option<Box<LoadedModel>>> {
        if !self.old.load(Acquire).is_null() {
            return None;
        }
        let p = self.next.swap(null_mut(), AcqRel);
        if p.is_null() {
            return None;
        }
        if p == revert_ptr() {
            return Some(None);
        }
        // SAFETY: created via `Box::into_raw` in `put` and uniquely taken by atomic swap.
        Some(Some(unsafe { Box::from_raw(p) }))
    }

    /// [audio-thread] True while a previously retired model is still waiting for main-thread collection.
    pub fn has_old(&self) -> bool {
        !self.old.load(Acquire).is_null()
    }

    /// [audio-thread] Hands back a replaced model for the main thread to drop.
    pub fn give_back(&self, model: Box<LoadedModel>) {
        debug_assert!(self.old.load(Acquire).is_null());
        self.old.store(Box::into_raw(model), Release);
    }

    /// [main-thread] Frees any model returned by the audio thread.
    pub fn collect(&self) {
        free_model(self.old.swap(null_mut(), AcqRel));
    }

    #[cfg(test)]
    pub fn stage_for_test(&self, model: Option<LoadedModel>) {
        let next = match model {
            Some(m) => Box::into_raw(Box::new(m)),
            None => revert_ptr(),
        };
        free_model(self.next.swap(next, AcqRel));
    }

    /// [main-thread] The chosen model, for an engine that starts.
    pub fn model(&self) -> Option<Box<LoadedModel>> {
        self.choice.lock().unwrap_or_else(PoisonError::into_inner).model.clone().map(Box::new)
    }

    pub fn item(&self) -> Option<Item> {
        self.choice.lock().unwrap_or_else(PoisonError::into_inner).item.clone()
    }

    pub fn deps(&self) -> Vec<AssetDep> {
        self.choice.lock().unwrap_or_else(PoisonError::into_inner).deps.clone()
    }

    pub fn sample_bytes(&self) -> u64 {
        self.choice.lock().unwrap_or_else(PoisonError::into_inner).model.as_ref().map_or(0, LoadedModel::sample_bytes)
    }

    /// [main-thread] The choice of a saved state: the installed item RFC 0052 matches it with.
    pub fn restore(&self, wanted: Option<Item>) {
        let Some(wanted) = wanted else { return self.put(Choice::default()) };
        let installed = self.installed();
        // The same item; else the same contents under another id; else the same id with other contents.
        let ranks: [&dyn Fn(&Item) -> bool; 3] = [&|i| *i == wanted, &|i| i.sha256 == wanted.sha256, &|i| i.id == wanted.id];
        for rank in ranks {
            for (item, path) in installed.iter().filter(|(i, _)| rank(i)) {
                match item::load(Path::new(path), &item.id, self) {
                    Ok((model, deps)) => return self.put(Choice { item: Some(item.clone()), model: Some(model), deps }),
                    Err(e) => self.warn(&e),
                }
            }
        }
        self.put(Choice { item: Some(wanted), model: None, deps: Vec::new() });
    }

    /// [main-thread] The installed items this build can read, with their paths; none on a host that does not list them.
    fn installed(&self) -> Vec<(Item, String)> {
        // SAFETY: the host's table for this id.
        let Some(assets) = (unsafe { self.extension::<sys::oscairn_host_assets>(sys::ids::OSCAIRN_EXT_ASSETS) }) else { return Vec::new() };
        let (Some(count), Some(get)) = (assets.item_count, assets.item_get) else { return Vec::new() };
        let Ok(kind) = CString::new(item::TYPE) else { return Vec::new() };
        // SAFETY: the host's calls on the main thread, as it asks, with a terminated string and one of its own structs.
        unsafe {
            (0..count(self.host, kind.as_ptr(), item::VERSION))
                .map_while(|i| {
                    let mut item = sys::oscairn_item::default();
                    get(self.host, i, &mut item).then_some(item)
                })
                .filter_map(|i| Some((Item { id: text(&i.id)?, sha256: text(&i.sha256)? }, text(&i.path)?)))
                .collect()
        }
    }

    /// # Safety
    /// On the main thread, with `T` the table CLAP or Oscairn's headers give for `id`.
    unsafe fn extension<T>(&self, id: &CStr) -> Option<&T> {
        // SAFETY: the host outlives the instance; the table is the caller's promise.
        unsafe { self.host.as_ref()?.get_extension?(self.host, id.as_ptr()).cast::<T>().as_ref() }
    }

    /// [main-thread]
    fn warn(&self, message: &str) {
        // SAFETY: the log extension's table; its call takes any thread and a terminated string.
        unsafe {
            if let (Some(log), Ok(message)) = (self.extension::<clap_host_log>(CLAP_EXT_LOG).and_then(|l| l.log), CString::new(message)) {
                log(self.host, CLAP_LOG_WARNING, message.as_ptr());
            }
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        free_model(self.next.swap(null_mut(), AcqRel));
        self.reset_streaming();
        self.collect();
    }
}

impl SampleResolver for Shared {
    fn resolve_waveform(&self, hex_id: &str) -> Option<PathBuf> {
        // SAFETY: host's `oscairn.assets` table on the main thread.
        let assets = unsafe {
            self.extension::<sys::oscairn_host_assets>(sys::ids::OSCAIRN_EXT_ASSETS)
                .or_else(|| self.extension::<sys::oscairn_host_assets>(sys::ids::OSCAIRN_EXT_ASSETS_DRAFT_4))
        }?;
        let resolve = assets.resolve?;
        let mut reference = sys::oscairn_asset_ref::default();
        // SAFETY: fixed-size buffers inside `reference`.
        unsafe {
            write(reference.path.as_mut_ptr(), reference.path.len(), &format!("waveform:{hex_id}"));
            write(reference.sha256.as_mut_ptr(), reference.sha256.len(), hex_id);
        }
        let mut path = [0 as c_char; 4096];
        let mut message = [0 as c_char; 256];
        // SAFETY: host's `resolve` on the main thread with valid buffers.
        let ok = unsafe { resolve(self.host, &mut reference, path.as_mut_ptr(), path.len() as u32, message.as_mut_ptr(), message.len() as u32) };
        ok.then(|| text(&path).map(PathBuf::from)).flatten()
    }

    fn resolve_sample(&self, hex_id: &str, raw_id: &[u8; 32]) -> Result<Option<Found>, String> {
        // SAFETY: host's `oscairn.assets` table on the main thread.
        let Some(assets) = (unsafe {
            self.extension::<sys::oscairn_host_assets>(sys::ids::OSCAIRN_EXT_ASSETS)
                .or_else(|| self.extension::<sys::oscairn_host_assets>(sys::ids::OSCAIRN_EXT_ASSETS_DRAFT_4))
        }) else {
            return Ok(None);
        };
        let Some(resolve_sample) = assets.resolve_sample else { return Ok(None) };
        let mut reference = sys::oscairn_asset_ref::default();
        // SAFETY: fixed-size buffers inside `reference`.
        unsafe {
            write(reference.path.as_mut_ptr(), reference.path.len(), &format!("sample:{hex_id}"));
            write(reference.sha256.as_mut_ptr(), reference.sha256.len(), hex_id);
        }
        let mut path = [0 as c_char; 4096];
        let mut message = [0 as c_char; 256];
        let mut at = sys::oscairn_sample_location::default();
        // SAFETY: host's `resolve_sample` on the main thread with valid buffers.
        let ok = unsafe { resolve_sample(self.host, &reference, path.as_mut_ptr(), path.len() as u32, &mut at, message.as_mut_ptr(), message.len() as u32) };
        if !ok {
            return Ok(None);
        }
        let path = text(&path).ok_or("the host gave no sample path")?;
        Found::at(Path::new(&path), at.offset, raw_id, at.length, at.preload).map(Some)
    }
}

/// The text of a C array, if it ends and is UTF-8.
fn text(chars: &[c_char]) -> Option<String> {
    let bytes: Vec<u8> = chars.iter().map(|&c| c as u8).collect();
    CStr::from_bytes_until_nul(&bytes).ok()?.to_str().ok().map(str::to_owned)
}

/// The `clap_plugin` the host sees.
#[repr(C)]
struct Given {
    plugin: clap_plugin,
    /// The SDK's own.
    inner: *const clap_plugin,
    shared: Arc<Shared>,
}

/// The plugin the SDK created, with the item picker.
///
/// # Safety
/// `inner` is a plugin of this binary the SDK just created for `host`, or null.
pub unsafe fn give(inner: *const clap_plugin, host: *const clap_host) -> *const clap_plugin {
    // SAFETY: the caller's.
    let Some(plugin) = (unsafe { inner.as_ref() }) else { return null() };
    let plugin = clap_plugin { init: Some(init), destroy: Some(destroy), get_extension: Some(get_extension), ..*plugin };
    Box::into_raw(Box::new(Given { plugin, inner, shared: Arc::new(Shared::new(host)) })).cast()
}

/// # Safety
/// `p` is a plugin `give` returned, not yet destroyed.
unsafe fn given<'a>(p: *const clap_plugin) -> &'a Given {
    // SAFETY: the caller's; the `clap_plugin` is the first field.
    unsafe { &*p.cast::<Given>() }
}

unsafe extern "C" fn init(p: *const clap_plugin) -> bool {
    if p.is_null() {
        return false;
    }
    // SAFETY: the host passes back our plugin, as in every function below.
    let g = unsafe { given(p) };
    STARTING.set(&g.shared);
    // SAFETY: the SDK's plugin and its own function, which catches panics.
    let ok = unsafe { (*g.inner).init.is_some_and(|f| f(g.inner)) };
    STARTING.set(null());
    ok
}

unsafe extern "C" fn destroy(p: *const clap_plugin) {
    if p.is_null() {
        return;
    }
    // SAFETY: made by `give`, destroyed once.
    let g = unsafe { Box::from_raw(p.cast_mut().cast::<Given>()) };
    // SAFETY: as init.
    unsafe {
        if let Some(f) = (*g.inner).destroy {
            f(g.inner);
        }
    }
}

unsafe extern "C" fn get_extension(p: *const clap_plugin, id: *const c_char) -> *const c_void {
    if p.is_null() {
        return null();
    }
    // SAFETY: the host's terminated id.
    if !id.is_null() && unsafe { CStr::from_ptr(id) } == sys::ids::OSCAIRN_EXT_ITEM_CHOICE {
        return std::ptr::from_ref(&ITEM_CHOICE).cast();
    }
    // SAFETY: as init.
    unsafe {
        let g = given(p);
        (*g.inner).get_extension.map_or(null(), |f| f(g.inner, id))
    }
}

static ITEM_CHOICE: sys::oscairn_plugin_item_choice = sys::oscairn_plugin_item_choice { set_item: Some(set_item), get_item: Some(get_item) };

/// Whether a C string is `wanted`.
///
/// # Safety
/// `s` is a terminated string or null.
unsafe fn is(s: *const c_char, wanted: &str) -> bool {
    // SAFETY: the caller's.
    !s.is_null() && unsafe { CStr::from_ptr(s) }.to_bytes() == wanted.as_bytes()
}

unsafe extern "C" fn set_item(
    p: *const clap_plugin,
    picker: *const c_char,
    kind: *const c_char,
    item: *const sys::oscairn_item,
    message: *mut c_char,
    capacity: u32,
) -> bool {
    // SAFETY: the host's strings, item and buffer, on the main thread.
    unsafe {
        if p.is_null() {
            write(message, capacity as usize, "null plugin");
            return false;
        }
        let g = given(p);
        let chosen = if !is(picker, PICKER) || !is(kind, item::TYPE) { Err("this plugin has no such picker".to_owned()) } else { choose(g, item.as_ref()) };
        match chosen {
            Ok(choice) => {
                g.shared.put(choice);
                if let Some(dirty) = g.shared.extension::<clap_host_state>(CLAP_EXT_STATE).and_then(|s| s.mark_dirty) {
                    dirty(g.shared.host);
                }
                true
            }
            Err(reason) => {
                write(message, capacity as usize, &reason);
                false
            }
        }
    }
}

/// The host's item, read and checked.
fn choose(g: &Given, item: Option<&sys::oscairn_item>) -> Result<Choice, String> {
    let Some(item) = item else { return Ok(Choice::default()) };
    let (Some(id), Some(sha256), Some(path)) = (text(&item.id), text(&item.sha256), text(&item.path)) else {
        return Err("the item's id, hash or path is not text".into());
    };
    let (loaded, deps) = item::load(Path::new(&path), &id, g.shared.as_ref())?;
    let mut now = 0.0;
    // SAFETY: the SDK's plugin, its parameter table and its own function, on the main thread.
    let known = unsafe {
        let params = (*g.inner).get_extension.map_or(null(), |f| f(g.inner, CLAP_EXT_PARAMS.as_ptr())).cast::<clap_plugin_params>();
        params.as_ref().and_then(|p| p.get_value).is_some_and(|f| f(g.inner, TYPE_PARAM, &mut now))
    };
    if !known || loaded.model.kind as u32 != now as u32 {
        return Err(format!("this model is for the Type {:?}", loaded.model.kind));
    }
    Ok(Choice { item: Some(Item { id, sha256 }), model: Some(loaded), deps })
}

unsafe extern "C" fn get_item(p: *const clap_plugin, picker: *const c_char, id: *mut c_char, sha256: *mut c_char) -> bool {
    if p.is_null() {
        return false;
    }
    // SAFETY: the host's strings, and two buffers of 65 bytes, on the main thread.
    unsafe {
        let Some(item) = is(picker, PICKER).then(|| given(p).shared.item()).flatten() else { return false };
        write(id, 65, &item.id);
        write(sha256, 65, &item.sha256);
        true
    }
}

/// Writes `s` and its end into a C buffer, cut at a character that fits.
///
/// # Safety
/// `to` has room for `capacity` bytes, or is null.
unsafe fn write(to: *mut c_char, capacity: usize, s: &str) {
    if to.is_null() || capacity == 0 {
        return;
    }
    let n = s.floor_char_boundary(capacity - 1);
    // SAFETY: n and the end fit `capacity`.
    unsafe {
        std::ptr::copy_nonoverlapping(s.as_ptr().cast(), to, n);
        *to.add(n) = 0;
    }
}
