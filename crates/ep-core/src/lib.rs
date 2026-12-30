// SPDX-License-Identifier: AGPL-3.0-or-later
//! Oscairn EP's engine: struck tines, reeds and strings, a pickup for each note, and the preamp they share.
//!
//! `no_std`, and nothing here allocates, locks or waits. [`Engine::render`] adds no latency but the 11 half samples of
//! the filter that takes the pickups' doubled rate back to one. No denormal number is ever kept, so the caller need not
//! set the processor to flush them.
#![no_std]

extern crate alloc;

mod model;
mod preamp;
mod sampled;
mod voice;

use alloc::boxed::Box;
use alloc::vec::Vec;
pub use model::{Attack, Cabinet, CabinetCurve, Clavinet, ClavinetPickup, ClavinetRocker, KeyVoicing, Kind, Mode, Model, Thump, TremoloShape, MODES};
use oscairn_sample_playback::stream::Streams;
use oscairn_sample_playback::Window;
use preamp::{Mechanics, Preamp, PreampVoicing};
pub use sampled::{LoadedModel, SampleBank, SampleRegion, SourceKind};
use voice::{Batch, Pickup, State, Strike, Voice};

/// The most notes that sound at once.
pub const MAX_POLYPHONY: usize = 256;
/// Room for that many, and for the ones they replace to fade.
const VOICES: usize = MAX_POLYPHONY + 16;
/// The engine works in runs of at most this many frames.
pub(crate) const CHUNK: usize = 32;

/// A note's address, as the host gave it. -1 in any field is "any" where a note is looked up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Note {
    pub id: i32,
    pub port: i16,
    pub channel: i16,
    pub key: i16,
}

impl Note {
    fn matches(&self, other: &Note) -> bool {
        let same = |a: i32, b: i32| a == -1 || b == -1 || a == b;
        let short = |a: i16, b: i16| same(a.into(), b.into());
        same(self.id, other.id) && short(self.port, other.port) && short(self.channel, other.channel) && short(self.key, other.key)
    }
}

/// What the player sets. Those of the strike (`kind` to `velocity`) apply from the next note, the others at once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub kind: Kind,
    /// 0 to 1; 0.5 is the model's own, as for every setting from 0 to 1 here but drive, noise and tremolo.
    pub hardness: f32,
    pub bell: f32,
    pub decay: f32,
    /// How much velocity matters: 0 plays every note alike.
    pub velocity: f32,
    pub pickup_distance: f32,
    pub pickup_symmetry: f32,
    pub damper: f32,
    /// 0: none.
    pub noise: f32,
    /// dB.
    pub bass: f32,
    pub treble: f32,
    /// 0: clean.
    pub drive: f32,
    pub tremolo_depth: f32,
    /// Hz.
    pub tremolo_rate: f32,
    pub tremolo_stereo: bool,
    /// dB.
    pub level: f32,
    pub polyphony: usize,
    /// Semitones, 0 to 24.
    pub pitch_bend_range: f32,
    /// Clavinet D6 pickup selector (`CB`, `CA`, `DB`, `DA`).
    pub clavinet_pickup: ClavinetPickup,
    /// Clavinet D6 yarn mute bar engagement (0 to 1).
    pub clavinet_mute: f32,
    /// Clavinet D6 4-band rocker EQ switches.
    pub clavinet_rocker: ClavinetRocker,
    /// Optional cabinet override (`None` = use active model's cabinet curve).
    pub cabinet: Option<Cabinet>,
    /// Optional tremolo shape override (`None` = use active model's tremolo shape).
    pub tremolo_shape: Option<TremoloShape>,
}

pub struct Engine {
    rate: f32,
    settings: Settings,
    built_in: [Model; 3],
    /// Voices drop before `installed` and `streams` so readers never outlive their views or ring pool.
    voices: Box<[Voice]>,
    installed: Option<Box<LoadedModel>>,
    /// Model waiting for sounding sampled voices to fade before swapping.
    next: Option<Option<Box<LoadedModel>>>,
    /// Previous model waiting for another thread to free.
    old: Option<Box<LoadedModel>>,
    /// Optional streaming ring pool (from `oscairn-sample-io::Streamer`) for large sampled EPs.
    streams: Option<Box<Streams>>,
    /// Scratch window for `oscairn-sample-playback` interpolation (no per-chunk stack zeroing).
    window: Window,
    /// Counts the changes to what a voice's modes are made with.
    stamp: u32,
    /// Preamp voicing captured from the last note struck (so changing Type leaves sounding notes alone).
    active_kind: Kind,
    active_cabinet: CabinetCurve,
    active_tremolo_shape: TremoloShape,
    active_tremolo_stereo: Option<bool>,
    active_model_rocker: ClavinetRocker,
    pickup: Pickup,
    /// How far the sustain pedal lifts the dampers: 0 to 1.
    lift: f32,
    /// Whether the sostenuto pedal (CC 66) is currently held down.
    sostenuto: bool,
    /// Normalized pitch wheel position: -1 to +1.
    pitch_bend: f32,
    /// Host voice-budget cap (0: no cap beyond `settings.polyphony`).
    voice_limit: usize,
    /// Monotonic birth counter assigned to each started/re-struck voice for oldest-first tie-breaking.
    next_order: u64,
    /// Cumulative count of streaming voices that fell behind (`Reader::late`) and faded out.
    stream_underruns: u64,
    mechanics: Mechanics,
    preamp: Preamp,
}

/// Where the pickup's settings put it.
fn pickup(s: &Settings) -> Pickup {
    Pickup { reach: libm::powf(8.0, 0.5 - s.pickup_distance), offset: 0.1 + 1.8 * s.pickup_symmetry }
}

impl Engine {
    /// The most notes that can end in one run.
    pub const VOICES: usize = VOICES;
    /// Fixed memory [`Engine::new`] allocates, including the engine itself and its voice pool.
    pub const BYTES: usize = core::mem::size_of::<Self>() + VOICES * core::mem::size_of::<Voice>();

    pub fn new(rate: f32, settings: Settings) -> Engine {
        let built_in = Kind::ALL.map(Model::built_in);
        let initial = built_in[settings.kind as usize];
        let voices = (0..VOICES).map(|_| Voice::free()).collect::<Vec<_>>().into_boxed_slice();
        Engine {
            rate,
            settings,
            built_in,
            voices,
            installed: None,
            next: None,
            old: None,
            streams: None,
            window: Window::default(),
            stamp: 0,
            active_kind: initial.kind,
            active_cabinet: initial.cabinet,
            active_tremolo_shape: initial.tremolo_shape,
            active_tremolo_stereo: initial.tremolo_stereo,
            active_model_rocker: initial.clavinet.rocker,
            pickup: pickup(&settings),
            lift: 0.0,
            sostenuto: false,
            pitch_bend: 0.0,
            voice_limit: 0,
            next_order: 0,
            stream_underruns: 0,
            mechanics: Mechanics::new(rate),
            preamp: Preamp::new(rate),
        }
    }

    /// Ends every note at once and puts the pedals up. The settings and the model stay.
    pub fn reset(&mut self) {
        let mut streams = self.streams.as_deref_mut();
        for v in self.voices.iter_mut() {
            v.sample.stop(streams.as_deref_mut());
            *v = Voice::free();
        }
        self.lift = 0.0;
        self.sostenuto = false;
        self.pitch_bend = 0.0;
        self.stream_underruns = 0;
        self.complete_pending_model();
        let m = self.model();
        self.active_kind = m.kind;
        self.active_cabinet = m.cabinet;
        self.active_tremolo_shape = m.tremolo_shape;
        self.active_tremolo_stereo = m.tremolo_stereo;
        self.active_model_rocker = m.clavinet.rocker;
        self.pickup = pickup(&self.settings);
        self.mechanics = Mechanics::new(self.rate);
        self.preamp = Preamp::new(self.rate);
    }

    pub fn set(&mut self, s: Settings) {
        let old = core::mem::replace(&mut self.settings, s);
        if (old.kind, old.bell, old.decay, old.clavinet_pickup, old.clavinet_mute) != (s.kind, s.bell, s.decay, s.clavinet_pickup, s.clavinet_mute) {
            self.stamp = self.stamp.wrapping_add(1);
        }
    }

    /// The model for its Type; the others, and every one with None, play the built-in. From the next note.
    pub fn set_model(&mut self, model: Option<Model>) {
        self.set_loaded_model(model.map(|m| Box::new(LoadedModel::modeled(m))));
    }

    /// Installs a modeled, hybrid, or sampled model. Any sounding sampled voices fade out before the sample bank
    /// swaps; the replaced model is returned via [`Engine::retired`] so it can be freed off the audio thread.
    pub fn set_loaded_model(&mut self, model: Option<Box<LoadedModel>>) {
        self.stamp = self.stamp.wrapping_add(1);
        if self.voices.iter().any(|v| v.state != State::Free && v.sample.active) {
            for v in self.voices.iter_mut().filter(|v| v.state != State::Free && v.sample.active) {
                v.fade_out(self.rate);
            }
            self.next = Some(model);
        } else {
            self.old = core::mem::replace(&mut self.installed, model);
        }
    }

    /// True while a model change is waiting for sounding sampled voices to fade out.
    pub fn is_changing(&self) -> bool {
        self.next.is_some()
    }

    /// True while a replaced model is waiting to be taken by [`Engine::retired`].
    pub fn has_retired(&self) -> bool {
        self.old.is_some()
    }

    /// Installs a queued model once no sampled voices remain active and the retirement slot is free.
    fn complete_pending_model(&mut self) {
        if self.next.is_some() && self.old.is_none() && !self.voices.iter().any(|v| v.state != State::Free && v.sample.active) {
            if let Some(streams) = self.streams.as_deref_mut() {
                for v in self.voices.iter_mut() {
                    v.sample.stop(Some(streams));
                }
            }
            if let Some(next_model) = self.next.take() {
                self.old = core::mem::replace(&mut self.installed, next_model);
            }
        }
    }

    /// Attaches or detaches the streaming ring pool (`oscairn-sample-io::Streamer`).
    pub fn set_streams(&mut self, streams: Option<Box<Streams>>) {
        if let Some(old) = self.streams.as_deref_mut() {
            for v in self.voices.iter_mut() {
                v.sample.stop(Some(old));
            }
        }
        self.streams = streams;
    }

    /// True if a streaming ring changed since the last call and the host should wake its I/O thread.
    pub fn take_stream_wake(&mut self) -> bool {
        self.streams.as_deref_mut().is_some_and(Streams::take_wake)
    }

    /// Cumulative count of streaming voices that experienced a disk-stream underrun (`Reader::late`).
    pub fn stream_underruns(&self) -> u64 {
        self.stream_underruns
    }

    /// Number of active voices currently holding a disk-streaming ring in `Streams`.
    pub fn streaming_voices(&self) -> usize {
        self.voices.iter().filter(|v| v.state != State::Free && v.sample.is_streaming()).count()
    }

    /// Ring capacity of the attached streaming pool (0 if none is attached).
    pub fn stream_capacity(&self) -> usize {
        self.streams.as_deref().map_or(0, Streams::capacity)
    }

    /// A replaced model no longer referenced by the audio thread, for the main thread to drop.
    pub fn retired(&mut self) -> Option<Box<LoadedModel>> {
        self.old.take()
    }

    fn model(&self) -> Model {
        self.installed.as_deref().filter(|m| m.model.kind == self.settings.kind).map_or(self.built_in[self.settings.kind as usize], |m| m.model)
    }

    fn active_source(&self) -> (Model, SourceKind) {
        match self.installed.as_deref().filter(|m| m.model.kind == self.settings.kind) {
            Some(m) => (m.model, m.source),
            None => (self.built_in[self.settings.kind as usize], SourceKind::Modeled),
        }
    }

    /// `ended` is given each note that is over: here the one whose string this strikes again.
    pub fn note_on(&mut self, note: Note, velocity: f32, mut ended: impl FnMut(Note)) {
        if self.quiet() {
            // Nothing is heard to glide.
            self.pickup = pickup(&self.settings);
        }
        let (model, source) = self.active_source();
        self.active_kind = model.kind;
        self.active_cabinet = model.cabinet;
        self.active_tremolo_shape = model.tremolo_shape;
        self.active_tremolo_stereo = model.tremolo_stereo;
        self.active_model_rocker = model.clavinet.rocker;
        let voicing = self.installed.as_deref().filter(|m| m.model.kind == self.settings.kind).map_or(KeyVoicing::NEUTRAL, |m| m.key_voicing(note.key));
        let s = &self.settings;
        let clavinet_pickup = if s.clavinet_pickup != ClavinetPickup::Cb { s.clavinet_pickup } else { model.clavinet.pickup };
        let clavinet_mute = (model.clavinet.mute + s.clavinet_mute).clamp(0.0, 1.0);
        let vel_clamped = if velocity.is_finite() { velocity.clamp(0.0, 1.0) } else { 0.0 };
        let strike = Strike {
            velocity: libm::powf(vel_clamped, 2.4 * s.velocity),
            hardness: s.hardness,
            bell: libm::powf(8.0, 2.0 * s.bell - 1.0) * (4.0 * s.bell).min(1.0),
            decay: libm::powf(4.0, 2.0 * s.decay - 1.0),
        };
        if s.noise > 0.0 {
            let mech_vel = 0.25 + 0.75 * vel_clamped;
            let noise_gain = 2.0 * s.noise * mech_vel;
            self.mechanics.strike(model.attack.thud_level * noise_gain, model.attack.click_level * noise_gain);
        }
        let string = Note { id: -1, ..note };
        let mut again = None;
        for (i, v) in self.voices.iter_mut().enumerate() {
            if v.state == State::Sounding && v.note.matches(&string) {
                if v.stamp == self.stamp && again.is_none() {
                    again = Some(i);
                } else {
                    v.fade_out(self.rate);
                }
            }
        }
        if let Some(i) = again {
            let bank = self.installed.as_deref().filter(|m| m.model.kind == self.settings.kind).and_then(|m| m.samples.as_ref());
            let order = self.next_order;
            self.next_order = self.next_order.wrapping_add(1);
            let v = &mut self.voices[i];
            ended(v.note);
            v.note = note;
            v.order = order;
            v.held = true;
            v.note_tuning = 0.0;
            v.volume_target = 1.0;
            v.set_damper(0.0);
            v.strike(&model, source, bank, self.streams.as_deref_mut(), voicing, strike, self.rate);
            return;
        }
        self.limit(self.effective_polyphony() - 1);
        let needs_stream_ring = source != SourceKind::Modeled
            && self.streams.is_some()
            && self
                .installed
                .as_deref()
                .filter(|m| m.model.kind == self.settings.kind)
                .and_then(|m| m.samples.as_ref())
                .is_some_and(|b| b.region_streams(note.key, strike.velocity));
        if needs_stream_ring {
            if let Some(cap) = self.streams.as_deref().map(Streams::capacity) {
                self.limit_streaming(cap.saturating_sub(1));
            }
        }
        // With 16 to fade there is a free voice unless a burst of notes comes within 4 ms: then the quietest is cut.
        let i = self.voices.iter().position(|v| v.state == State::Free).or_else(|| self.quietest(|v| v.state == State::Fading));
        let Some(i) = i else { return };
        if self.voices[i].state != State::Free {
            ended(self.voices[i].note);
        }
        let order = self.next_order;
        self.next_order = self.next_order.wrapping_add(1);
        let pitch_semitones = self.pitch_bend * self.settings.pitch_bend_range;
        let bank = self.installed.as_deref().filter(|m| m.model.kind == self.settings.kind).and_then(|m| m.samples.as_ref());
        let v = &mut self.voices[i];
        v.start(
            note,
            self.stamp,
            &model,
            source,
            bank,
            self.streams.as_deref_mut(),
            voicing,
            clavinet_pickup,
            clavinet_mute,
            strike,
            pitch_semitones,
            self.rate,
        );
        v.order = order;
        if source == SourceKind::Modeled {
            v.strike(&model, source, bank, self.streams.as_deref_mut(), voicing, strike, self.rate);
        } else if source == SourceKind::Hybrid {
            // Hybrid: sample already triggered in `start`; strike the physical resonator without re-triggering the sample.
            v.strike(&model, SourceKind::Modeled, None, None, voicing, strike, self.rate);
        }
    }

    fn effective_polyphony(&self) -> usize {
        let cap = if self.voice_limit == 0 { MAX_POLYPHONY } else { self.voice_limit.min(MAX_POLYPHONY) };
        self.settings.polyphony.min(cap).clamp(1, MAX_POLYPHONY)
    }

    /// Sets a host voice-budget limit (0: no cap beyond `settings.polyphony`), fading excess voices.
    pub fn set_voice_limit(&mut self, limit: usize) {
        self.voice_limit = limit;
        self.limit(self.effective_polyphony());
    }

    /// Fades notes out until at most `keep` sound: released unlatched ones first, the quietest first.
    fn limit(&mut self, keep: usize) {
        for _ in keep..self.voices.iter().filter(|v| v.state == State::Sounding).count() {
            let next = self.quietest(|v| v.state == State::Sounding && !v.held && !v.sostenuto).or_else(|| self.quietest(|v| v.state == State::Sounding));
            if let Some(i) = next {
                self.voices[i].fade_out(self.rate);
            }
        }
    }

    /// Fades streaming voices out until at most `keep` sounding voices hold a stream ring:
    /// releasing (not held or sostenuto) quietest/oldest first, then any sounding streaming voice.
    fn limit_streaming(&mut self, keep: usize) {
        let sounding_streaming = self.voices.iter().filter(|v| v.state == State::Sounding && v.sample.is_streaming()).count();
        for _ in keep..sounding_streaming {
            let next = self
                .quietest_oldest(|v| v.state == State::Sounding && v.sample.is_streaming() && !v.held && !v.sostenuto)
                .or_else(|| self.quietest_oldest(|v| v.state == State::Sounding && v.sample.is_streaming()));
            if let Some(i) = next {
                self.voices[i].fade_out(self.rate);
            }
        }
    }

    fn quietest(&self, of: impl Fn(&Voice) -> bool) -> Option<usize> {
        let of = self.voices.iter().enumerate().filter(|(_, v)| of(v));
        of.min_by(|(_, a), (_, b)| a.swing.total_cmp(&b.swing)).map(|(i, _)| i)
    }

    fn quietest_oldest(&self, of: impl Fn(&Voice) -> bool) -> Option<usize> {
        let of = self.voices.iter().enumerate().filter(|(_, v)| of(v));
        of.min_by(|(_, a), (_, b)| a.swing.total_cmp(&b.swing).then_with(|| a.order.cmp(&b.order))).map(|(i, _)| i)
    }

    /// `velocity` is the key's speed on its way up; 0, which most keyboards send, is an even one.
    pub fn note_off(&mut self, note: Note, velocity: f32) {
        let mut energy = 0.0f32;
        for v in self.voices.iter_mut().filter(|v| v.state == State::Sounding && v.held && v.note.matches(&note)) {
            v.held = false;
            if !v.sostenuto {
                let w = 0.25 + 0.75 * v.swing.min(1.0);
                energy += w * w;
            }
        }
        let speed = if velocity > 0.0 { 0.5 + velocity.min(1.0) } else { 1.0 };
        self.land(libm::sqrtf(energy) * speed * (1.0 - self.lift));
    }

    /// Ends a note now, in a few milliseconds.
    pub fn choke(&mut self, note: Note) {
        for v in self.voices.iter_mut().filter(|v| v.note.matches(&note)) {
            v.fade_out(self.rate);
        }
    }

    /// The sustain pedal (CC 64), 0 to 1. Between, the dampers rest lightly; pressed again, it catches what still sounds.
    pub fn pedal(&mut self, position: f32) {
        if !position.is_finite() {
            return;
        }
        let lift = ((position - 0.3) / 0.4).clamp(0.0, 1.0);
        let mut energy = 0.0f32;
        for v in self.voices.iter().filter(|v| v.state == State::Sounding && !v.held && !v.sostenuto) {
            let w = 0.25 + 0.75 * v.swing.min(1.0);
            energy += w * w;
        }
        // The dampers of the notes it held land together.
        self.land(libm::sqrtf(energy) * (self.lift - lift).max(0.0));
        self.lift = lift;
    }

    /// The sostenuto pedal (CC 66): latches keys currently held when pressed, without latching newly struck notes.
    pub fn sostenuto(&mut self, down: bool) {
        if down && !self.sostenuto {
            for v in self.voices.iter_mut().filter(|v| v.state == State::Sounding && v.held) {
                v.sostenuto = true;
            }
        } else if !down && self.sostenuto {
            let mut energy = 0.0f32;
            for v in self.voices.iter_mut().filter(|v| v.state == State::Sounding && v.sostenuto) {
                v.sostenuto = false;
                if !v.held {
                    let w = 0.25 + 0.75 * v.swing.min(1.0);
                    energy += w * w;
                }
            }
            self.land(libm::sqrtf(energy) * (1.0 - self.lift));
        }
        self.sostenuto = down;
    }

    /// Normalized pitch wheel position: -1 to +1.
    pub fn pitch_bend(&mut self, bend: f32) {
        if bend.is_finite() {
            self.pitch_bend = bend.clamp(-1.0, 1.0);
        }
    }

    /// Per-note tuning offset in semitones (`CLAP_NOTE_EXPRESSION_TUNING`).
    pub fn set_note_tuning(&mut self, note: Note, semitones: f32) {
        if !semitones.is_finite() {
            return;
        }
        let semitones = semitones.clamp(-120.0, 120.0);
        for v in self.voices.iter_mut().filter(|v| v.state != State::Free && v.note.matches(&note)) {
            v.note_tuning = semitones;
        }
    }

    /// Per-note linear gain (`CLAP_NOTE_EXPRESSION_VOLUME`).
    pub fn set_note_volume(&mut self, note: Note, volume: f32) {
        if !volume.is_finite() {
            return;
        }
        let volume = volume.clamp(0.0, 4.0);
        for v in self.voices.iter_mut().filter(|v| v.state != State::Free && v.note.matches(&note)) {
            v.volume_target = volume;
        }
    }

    /// Every sounding voice (fading included): its note and current loudness estimate.
    pub fn active_notes(&self) -> impl Iterator<Item = (Note, f32)> + '_ {
        self.voices.iter().filter(|v| v.state != State::Free).map(|v| (v.note, v.loudness()))
    }

    fn land(&mut self, strength: f32) {
        let level = strength * 2.0 * self.settings.noise * self.model().thump.level;
        if level > 0.0 {
            self.mechanics.land(level);
        }
    }

    /// Nothing sounds, and nothing will until a note comes.
    pub fn quiet(&self) -> bool {
        self.preamp.rested && self.mechanics.quiet() && self.sounding() == 0
    }

    /// The voices in use, those fading included.
    pub fn sounding(&self) -> usize {
        self.voices.iter().filter(|v| v.state != State::Free).count()
    }

    /// Renders into both sides, replacing what they hold. `ended` is given each note that is over.
    pub fn render(&mut self, left: &mut [f32], right: &mut [f32], mut ended: impl FnMut(Note)) {
        let len = left.len().min(right.len());
        left[len..].fill(0.0);
        right[len..].fill(0.0);
        if len == 0 {
            self.complete_pending_model();
            return;
        }
        self.complete_pending_model();
        self.limit(self.effective_polyphony());
        let active_model = self.model();
        let thump = active_model.thump;
        let attack = active_model.attack;
        let damp_rate = libm::powf(4.0, 1.0 - 2.0 * self.settings.damper);
        let bend_semitones = self.pitch_bend * self.settings.pitch_bend_range;
        for (left, right) in left[..len].chunks_mut(CHUNK).zip(right[..len].chunks_mut(CHUNK)) {
            if self.quiet() {
                left.fill(0.0);
                right.fill(0.0);
                continue;
            }
            let n = left.len();
            let to = pickup(&self.settings);
            let near = (n as f32 / (0.02 * self.rate)).min(1.0);
            self.pickup.reach += (to.reach - self.pickup.reach) * near;
            self.pickup.offset += (to.offset - self.pickup.offset) * near;

            let mut bus_l = [0.0f32; 2 * CHUNK];
            let mut bus_r = [0.0f32; 2 * CHUNK];
            let bus_l = &mut bus_l[..2 * n];
            let bus_r = &mut bus_r[..2 * n];
            let up = (1.0 - self.lift) * (1.0 - self.lift) * damp_rate;
            let smooth = (n as f32 / (0.005 * self.rate)).min(1.0);
            let bank = self.installed.as_deref().and_then(|m| m.samples.as_ref());
            let mut batch = Batch::EMPTY;
            let mut over = |v: &mut Voice, streams: Option<&mut Streams>| {
                v.sample.stop(streams);
                v.state = State::Free;
                ended(v.note);
            };
            for i in 0..self.voices.len() {
                let v = &mut self.voices[i];
                if v.state == State::Free {
                    continue;
                }
                let target = if v.held || v.sostenuto { 0.0 } else { up };
                let next = v.damper() + (target - v.damper()) * smooth;
                v.set_damper(if libm::fabsf(target - next) < 1e-4 { target } else { next });
                let pitch_target = bend_semitones + v.note_tuning;
                let pitch_next = v.pitch() + (pitch_target - v.pitch()) * smooth;
                v.set_pitch(if libm::fabsf(pitch_target - pitch_next) < 1e-4 { pitch_target } else { pitch_next }, self.rate);
                batch.render(
                    &mut self.voices,
                    i,
                    bus_l,
                    bus_r,
                    self.pickup,
                    bank,
                    self.streams.as_deref_mut(),
                    &mut self.window,
                    self.rate,
                    &mut self.stream_underruns,
                    &mut over,
                );
            }
            batch.flush(&mut self.voices, bus_l, bus_r, bank, self.streams.as_deref_mut(), &mut self.window, self.rate, &mut self.stream_underruns, &mut over);
            self.complete_pending_model();
            let mut noise = [0.0f32; CHUNK];
            self.mechanics.run(&thump, &attack, &mut noise[..n]);
            let preamp_voicing = PreampVoicing {
                kind: self.active_kind,
                cabinet: self.settings.cabinet.map_or(self.active_cabinet, Cabinet::curve),
                tremolo_shape: self.settings.tremolo_shape.unwrap_or(self.active_tremolo_shape),
                tremolo_stereo: self.active_tremolo_stereo.unwrap_or(self.settings.tremolo_stereo),
                rocker: self.active_model_rocker.combine(self.settings.clavinet_rocker),
            };
            self.preamp.run(bus_l, bus_r, &noise, preamp_voicing, &self.settings, left, right);
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(streams) = self.streams.as_deref_mut() {
            for v in self.voices.iter_mut() {
                v.sample.stop(Some(streams));
            }
        }
    }
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            kind: Kind::Tine,
            hardness: 0.5,
            bell: 0.5,
            decay: 0.5,
            velocity: 0.5,
            pickup_distance: 0.5,
            pickup_symmetry: 0.5,
            damper: 0.5,
            noise: 0.5,
            bass: 0.0,
            treble: 0.0,
            drive: 0.0,
            tremolo_depth: 0.0,
            tremolo_rate: 5.0,
            tremolo_stereo: true,
            level: 0.0,
            polyphony: MAX_POLYPHONY,
            pitch_bend_range: 2.0,
            clavinet_pickup: ClavinetPickup::Cb,
            clavinet_mute: 0.0,
            clavinet_rocker: ClavinetRocker::OFF,
            cabinet: None,
            tremolo_shape: None,
        }
    }
}
