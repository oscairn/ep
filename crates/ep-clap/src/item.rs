// SPDX-License-Identifier: AGPL-3.0-or-later
//! Model items (RFC 0052): the document of an installed electric piano, `docs/models.md`. A file is outside input: its
//! size, every field and every range are checked before the engine sees a value.

use oscairn_ep_core::{Kind, LoadedModel, Mode, Model, SampleBank, SampleRegion, SourceKind, Thump, MODES};
use oscairn_sample_io::pack::{Decoder, Found, Pack};
use oscairn_sample_playback::SampleView;
use samplepack::waveform::{Waveform, MAX_BYTES as MAX_WAVEFORM_BYTES};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};

/// The item type, and its document's `format`.
pub const TYPE: &str = "org.oscairn.ep.model";
/// The newest document version this build reads.
pub const VERSION: u32 = 1;
const MAX_BYTES: u64 = 64 * 1024;
/// Maximum decoded PCM sample bytes held in memory per model (128 MiB).
const MAX_SAMPLE_BYTES: u64 = 128 << 20;

/// A waveform reference in a `"hybrid"` or `"sampled"` EP model's `notes` section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaveformRef {
    Id([u8; 32], String),
    Local(String),
}

/// Parsed `notes` section of a `"hybrid"` or `"sampled"` EP model.
#[derive(Clone, Debug, PartialEq)]
pub struct NotesSpec {
    pub waveform: WaveformRef,
    pub level: f32,
}

/// Parsed EP model document before sample loading.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedItem {
    pub id: String,
    pub source: SourceKind,
    pub model: Model,
    pub notes: Option<NotesSpec>,
}

/// An external audio asset dependency (waveform or sample) for `oscairn.asset-dependencies`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetDep {
    pub path: String,
    pub sha256: String,
}

/// Resolves content-addressed waveforms and samples through the host (`oscairn.assets/draft-5`).
pub trait SampleResolver {
    fn resolve_waveform(&self, hex_id: &str) -> Option<PathBuf>;
    fn resolve_sample(&self, hex_id: &str, raw_id: &[u8; 32]) -> Result<Option<Found>, String>;
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    format: String,
    version: u32,
    info: Info,
    source: String,
    notes: Option<NotesDocument>,
    modes: Option<Vec<ModeDocument>>,
    decay: Option<[f32; 2]>,
    contact: Option<f32>,
    reach: Option<f32>,
    offset: Option<f32>,
    corner: Option<f32>,
    damper: Option<f32>,
    thump: Option<ThumpDocument>,
    level: Option<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotesDocument {
    waveform: String,
    level: Option<f32>,
}

/// The host's block: only what the plugin needs is read.
#[derive(Deserialize)]
struct Info {
    id: String,
    fits: Fits,
}

#[derive(Deserialize)]
struct Fits {
    #[serde(rename = "type")]
    kind: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModeDocument {
    ratio: f32,
    level: f32,
    decay: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThumpDocument {
    level: f32,
    hz: f32,
    decay: f32,
    noise: f32,
}

fn within(name: &str, value: f32, low: f32, high: f32) -> Result<f32, String> {
    if (low..=high).contains(&value) {
        Ok(value)
    } else {
        Err(format!("{name} is {value}: {low} to {high}"))
    }
}

fn parse_hex_id(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let bytes = s.as_bytes();
    for (i, slot) in out.iter_mut().enumerate() {
        let nibble = |b: u8| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        };
        *slot = (nibble(bytes[2 * i])? << 4) | nibble(bytes[2 * i + 1])?;
    }
    Some(out)
}

fn hex_string(id: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in id {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn parse_waveform_ref(s: &str) -> Result<WaveformRef, String> {
    if let Some(raw) = parse_hex_id(s) {
        return Ok(WaveformRef::Id(raw, s.to_ascii_lowercase()));
    }
    if s.is_empty()
        || s.len() > 256
        || s.starts_with('/')
        || s.contains('\\')
        || s.chars().any(char::is_control)
        || s.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
        || !s.ends_with(".owf")
    {
        return Err(format!("notes.waveform: {s:?} is neither a 64-hex waveform id nor a relative .owf path"));
    }
    Ok(WaveformRef::Local(s.to_owned()))
}

/// Parses an EP model document into its full [`ParsedItem`].
pub fn parse_item(text: &str) -> Result<ParsedItem, String> {
    // The format and version first: a newer document may have fields this build does not know.
    let head: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if head["format"] != TYPE {
        return Err(format!("not an electric piano model (its format is not {TYPE})"));
    }
    if head["version"] != VERSION {
        return Err(format!("version {} is not one this plugin reads ({VERSION})", head["version"]));
    }
    let d: Document = serde_json::from_str(text).map_err(|e| e.to_string())?;
    debug_assert!(d.format == TYPE && d.version == VERSION);
    let source = match d.source.as_str() {
        "modeled" => SourceKind::Modeled,
        "hybrid" => SourceKind::Hybrid,
        "sampled" => SourceKind::Sampled,
        _ => return Err(format!("source is {:?}, not \"modeled\", \"hybrid\" or \"sampled\"", d.source)),
    };
    let notes = match (source, d.notes) {
        (SourceKind::Modeled, Some(_)) => return Err("a modeled electric piano may not have \"notes\"".into()),
        (SourceKind::Modeled, None) => None,
        (SourceKind::Hybrid | SourceKind::Sampled, None) => return Err("a hybrid or sampled electric piano must have \"notes\"".into()),
        (SourceKind::Hybrid | SourceKind::Sampled, Some(n)) => {
            let waveform = parse_waveform_ref(&n.waveform)?;
            let level = match n.level {
                Some(v) => within("notes.level", v, 0.0, 4.0)?,
                None => 1.0,
            };
            Some(NotesSpec { waveform, level })
        }
    };
    if d.info.id.is_empty() || d.info.id.len() > 64 {
        return Err("info.id is not 1 to 64 bytes".into());
    }
    let kind = *Kind::ALL.get(d.info.fits.kind as usize).ok_or_else(|| format!("info.fits.type is {}: 0 to 2", d.info.fits.kind))?;
    let mut m = Model::built_in(kind);
    if let Some(modes) = d.modes {
        if modes.is_empty() || modes.len() > MODES {
            return Err(format!("modes has {} entries: 1 to {MODES}", modes.len()));
        }
        if modes[0].ratio != 1.0 || modes[0].level != 1.0 {
            return Err("the first of modes is the note itself: ratio 1 and level 1".into());
        }
        m.modes = [Mode { ratio: 1.0, level: 0.0, decay: 1.0 }; MODES];
        for (to, from) in m.modes.iter_mut().zip(modes) {
            *to = Mode {
                ratio: within("modes.ratio", from.ratio, 0.1, 200.0)?,
                level: within("modes.level", from.level, -4.0, 4.0)?,
                decay: within("modes.decay", from.decay, 0.001, 4.0)?,
            };
        }
    }
    if let Some([low, high]) = d.decay {
        m.decay = [within("decay", low, 0.05, 60.0)?, within("decay", high, 0.05, 60.0)?];
    }
    for (name, value, to, low, high) in [
        ("contact", d.contact, &mut m.contact, 0.05, 10.0),
        ("reach", d.reach, &mut m.reach, 0.01, 4.0),
        ("offset", d.offset, &mut m.offset, 0.0, 4.0),
        ("corner", d.corner, &mut m.corner, 0.0, 5000.0),
        ("damper", d.damper, &mut m.damper, 0.01, 5.0),
        ("level", d.level, &mut m.level, 0.0, 4.0),
    ] {
        if let Some(value) = value {
            *to = within(name, value, low, high)?;
        }
    }
    if let Some(t) = d.thump {
        m.thump = Thump {
            level: within("thump.level", t.level, 0.0, 1.0)?,
            hz: within("thump.hz", t.hz, 20.0, 2000.0)?,
            decay: within("thump.decay", t.decay, 0.005, 1.0)?,
            noise_hz: within("thump.noise", t.noise, 20.0, 10000.0)?,
        };
    }
    Ok(ParsedItem { id: d.info.id, source, model: m, notes })
}

/// A document's id and model (kept for compatibility with Milestone 1 callers/tests).
pub fn parse(text: &str) -> Result<(String, Model), String> {
    let parsed = parse_item(text)?;
    Ok((parsed.id, parsed.model))
}

fn read_text(path: &Path) -> Result<String, String> {
    let fail = |e: String| format!("{}: {e}", path.display());
    let kind = std::fs::symlink_metadata(path).map_err(|e| fail(e.to_string()))?;
    if !kind.is_file() {
        return Err(fail("not a plain file".into()));
    }
    let mut text = String::new();
    std::fs::File::open(path).and_then(|f| f.take(MAX_BYTES + 1).read_to_string(&mut text)).map_err(|e| fail(e.to_string()))?;
    if text.len() as u64 > MAX_BYTES {
        return Err(fail(format!("larger than {MAX_BYTES} bytes")));
    }
    Ok(text)
}

/// Reads an installed item's document, which must have the id the host gave.
pub fn read(path: &Path, id: &str) -> Result<Model, String> {
    let fail = |e: String| format!("{}: {e}", path.display());
    let text = read_text(path)?;
    let parsed = parse_item(&text).map_err(fail)?;
    if parsed.id != id {
        return Err(fail(format!("its id is {}, not {id}", parsed.id)));
    }
    Ok(parsed.model)
}

/// Reads an installed item's document and loads its `.owf`/`.osp` samples if `"hybrid"` or `"sampled"`.
pub fn load(path: &Path, id: &str, resolver: &dyn SampleResolver) -> Result<(LoadedModel, Vec<AssetDep>), String> {
    let fail = |e: String| format!("{}: {e}", path.display());
    let text = read_text(path)?;
    let parsed = parse_item(&text).map_err(fail)?;
    if parsed.id != id {
        return Err(fail(format!("its id is {}, not {id}", parsed.id)));
    }
    let Some(notes) = &parsed.notes else {
        return Ok((LoadedModel::modeled(parsed.model), Vec::new()));
    };
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let (bank, deps) = load_samples(notes, dir, resolver).map_err(fail)?;
    Ok((LoadedModel { model: parsed.model, source: parsed.source, samples: Some(bank) }, deps))
}

fn scan_local_packs(dir: &Path) -> HashMap<[u8; 32], Found> {
    let mut found = HashMap::new();
    for folder in [dir.to_path_buf(), dir.join("samples")] {
        let Ok(entries) = std::fs::read_dir(&folder) else { continue };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| Some(e.ok()?.path())).filter(|p| p.extension().and_then(|s| s.to_str()) == Some("osp")).collect();
        paths.sort();
        for path in paths {
            if let Ok(pack) = Pack::open(&path) {
                for (id, loc) in pack.samples() {
                    found.entry(id).or_insert(loc);
                }
            }
        }
    }
    found
}

fn db_to_gain(centi_db: i32) -> f32 {
    10.0f32.powf((centi_db as f32 * 0.01) / 20.0)
}

fn load_samples(spec: &NotesSpec, dir: &Path, resolver: &dyn SampleResolver) -> Result<(SampleBank, Vec<AssetDep>), String> {
    let (wf_path, expected) = match &spec.waveform {
        WaveformRef::Id(raw, hex) => (resolver.resolve_waveform(hex).unwrap_or_else(|| dir.join(format!("{hex}.owf"))), Some(*raw)),
        WaveformRef::Local(rel) => (dir.join(rel), None),
    };
    let mut wf_bytes = Vec::new();
    std::fs::File::open(&wf_path)
        .map_err(|e| format!("cannot open waveform {}: {e}", wf_path.display()))?
        .take(MAX_WAVEFORM_BYTES as u64 + 1)
        .read_to_end(&mut wf_bytes)
        .map_err(|e| format!("cannot read waveform {}: {e}", wf_path.display()))?;
    let wf = Waveform::parse(&wf_bytes).map_err(|e| format!("invalid waveform (samplepack status {})", e.code()))?;
    let wf_id = wf.id();
    if let Some(exp) = expected {
        if wf_id != exp {
            return Err("waveform content does not match its id".into());
        }
    }
    let wf_hex = hex_string(&wf_id);
    let mut deps = vec![AssetDep { path: format!("waveform:{wf_hex}"), sha256: wf_hex }];

    let mut sample_map: BTreeMap<[u8; 32], u16> = BTreeMap::new();
    let mut sample_ids: Vec<[u8; 32]> = Vec::new();
    let mut regions = Vec::with_capacity(wf.banks());
    for i in 0..wf.banks() {
        let Some(bank) = wf.bank(i) else { continue };
        let Some(sid) = wf.samples().get(usize::from(bank.sample)).copied() else {
            return Err("waveform bank references missing sample index".into());
        };
        let idx = match sample_map.get(&sid) {
            Some(&idx) => idx,
            None => {
                let idx = u16::try_from(sample_ids.len()).map_err(|_| "too many samples in model".to_owned())?;
                sample_map.insert(sid, idx);
                sample_ids.push(sid);
                idx
            }
        };
        regions.push(SampleRegion {
            key_lo: bank.key_lo,
            key_hi: bank.key_hi,
            vel_lo: bank.vel_lo,
            vel_hi: bank.vel_hi,
            root: bank.root,
            transpose: bank.transpose,
            tune_cents: bank.tune as f32 * 0.01,
            gain: db_to_gain(bank.level),
            start: bank.start,
            end: bank.end,
            loop_start: bank.loop_start,
            loop_end: bank.loop_end,
            looped: bank.loop_mode != 0,
            sample: idx,
        });
    }

    let mut local_packs: Option<HashMap<[u8; 32], Found>> = None;
    let mut decoder = Decoder::new();
    let mut total_bytes: u64 = 0;
    let mut samples = Vec::with_capacity(sample_ids.len());

    for sid in &sample_ids {
        let hex = hex_string(sid);
        let found = match resolver.resolve_sample(&hex, sid)? {
            Some(f) => f,
            None => {
                let packs = local_packs.get_or_insert_with(|| scan_local_packs(dir));
                packs.remove(sid).ok_or_else(|| format!("sample {hex} is not installed"))?
            }
        };
        let record = found.check().map_err(|e| format!("sample {hex}: {e}"))?;
        let info = record.info();
        total_bytes += u64::from(info.frames) * u64::from(info.channels) * 2;
        if total_bytes > MAX_SAMPLE_BYTES {
            return Err(format!("the model's samples need more than {} MiB", MAX_SAMPLE_BYTES >> 20));
        }
        let mut pcm = vec![0i16; info.frames as usize * info.channels as usize];
        record.read(0, &mut pcm, &mut decoder).map_err(|e| format!("sample {hex}: {e}"))?;
        let view = SampleView::whole(&pcm, info.channels as u8, info.rate as f32).map_err(|e| format!("sample {hex}: {e}"))?;
        samples.push(view);
        deps.push(AssetDep { path: format!("sample:{hex}"), sha256: hex });
    }

    Ok((SampleBank { samples, regions, level: spec.level }, deps))
}
