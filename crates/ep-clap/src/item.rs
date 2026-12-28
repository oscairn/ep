// SPDX-License-Identifier: AGPL-3.0-or-later
//! Model items (RFC 0052): the document of an installed electric piano, `docs/models.md`. A file is outside input: its
//! size, every field and every range are checked before the engine sees a value.

use oscairn_ep_core::{
    Attack, Cabinet, CabinetCurve, ClavinetPickup, KeyVoicing, Kind, LoadedModel, Mode, Model, SampleBank, SampleRegion, SourceKind, Thump, TremoloShape, MODES,
};
use oscairn_sample_io::loader::{HEAD_FRAMES, MAX_LOOP_BODY};
use oscairn_sample_io::pack::{Decoder, Found, Pack, Record};
use oscairn_sample_io::streamer::Frames;
use oscairn_sample_playback::view::{Loop, GUARD_POST, GUARD_PRE, OVERREAD};
use oscairn_sample_playback::SampleView;
use samplepack::pack::{RecordInfo, MAX_PACK};
use samplepack::waveform::{Waveform, MAX_BYTES as MAX_WAVEFORM_BYTES};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The item type, and its document's `format`.
pub const TYPE: &str = "org.oscairn.ep.model";
/// The newest document version this build reads.
pub const VERSION: u32 = 1;
const MAX_BYTES: u64 = 64 * 1024;
/// Models with total decoded PCM at or below this threshold (64 MiB) stay 100% RAM-resident with zero disk-thread
/// wakeups. Larger sampled models preload only the attack head (~250 ms) and stream sustain tails via
/// `oscairn-sample-io::Streamer`.
pub const STREAM_THRESHOLD_BYTES: u64 = 64 << 20;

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
    pub voicing: Option<Box<[KeyVoicing; 128]>>,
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
    attack: Option<AttackDocument>,
    cabinet: Option<CabinetDocument>,
    tremolo: Option<TremoloDocument>,
    clavinet: Option<ClavinetDocument>,
    voicing: Option<Vec<VoicingDocument>>,
    level: Option<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttackDocument {
    #[serde(rename = "thudLevel")]
    thud_level: Option<f32>,
    #[serde(rename = "thudHz")]
    thud_hz: Option<f32>,
    #[serde(rename = "thudDecay")]
    thud_decay: Option<f32>,
    #[serde(rename = "clickLevel")]
    click_level: Option<f32>,
    #[serde(rename = "clickLoHz")]
    click_lo_hz: Option<f32>,
    #[serde(rename = "clickHiHz")]
    click_hi_hz: Option<f32>,
    #[serde(rename = "clickDecay")]
    click_decay: Option<f32>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CabinetDocument {
    Preset(String),
    Curve(CabinetCurveDocument),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CabinetCurveDocument {
    #[serde(rename = "hpHz")]
    hp_hz: Option<f32>,
    #[serde(rename = "lpHz")]
    lp_hz: Option<f32>,
    #[serde(rename = "bodyHz")]
    body_hz: Option<f32>,
    #[serde(rename = "bodyGain")]
    body_gain: Option<f32>,
    #[serde(rename = "midLoHz")]
    mid_lo_hz: Option<f32>,
    #[serde(rename = "midHiHz")]
    mid_hi_hz: Option<f32>,
    #[serde(rename = "midGain")]
    mid_gain: Option<f32>,
    #[serde(rename = "presLoHz")]
    pres_lo_hz: Option<f32>,
    #[serde(rename = "presHiHz")]
    pres_hi_hz: Option<f32>,
    #[serde(rename = "presGain")]
    pres_gain: Option<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TremoloDocument {
    shape: Option<String>,
    stereo: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClavinetDocument {
    pickup: Option<String>,
    rocker: Option<RockerDocument>,
    mute: Option<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RockerDocument {
    brilliant: Option<bool>,
    treble: Option<bool>,
    medium: Option<bool>,
    soft: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VoicingDocument {
    key: u8,
    tune: Option<f32>,
    level: Option<f32>,
    bell: Option<f32>,
    bark: Option<f32>,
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
    if let Some(a) = d.attack {
        m.attack = Attack {
            thud_level: match a.thud_level {
                Some(v) => within("attack.thudLevel", v, 0.0, 1.0)?,
                None => m.attack.thud_level,
            },
            thud_hz: match a.thud_hz {
                Some(v) => within("attack.thudHz", v, 20.0, 2000.0)?,
                None => m.attack.thud_hz,
            },
            thud_decay: match a.thud_decay {
                Some(v) => within("attack.thudDecay", v, 0.002, 0.5)?,
                None => m.attack.thud_decay,
            },
            click_level: match a.click_level {
                Some(v) => within("attack.clickLevel", v, 0.0, 1.0)?,
                None => m.attack.click_level,
            },
            click_lo_hz: match a.click_lo_hz {
                Some(v) => within("attack.clickLoHz", v, 50.0, 12000.0)?,
                None => m.attack.click_lo_hz,
            },
            click_hi_hz: match a.click_hi_hz {
                Some(v) => within("attack.clickHiHz", v, 100.0, 18000.0)?,
                None => m.attack.click_hi_hz,
            },
            click_decay: match a.click_decay {
                Some(v) => within("attack.clickDecay", v, 0.001, 0.2)?,
                None => m.attack.click_decay,
            },
        };
        if m.attack.click_lo_hz >= m.attack.click_hi_hz {
            return Err("attack.clickLoHz must be less than attack.clickHiHz".into());
        }
    }
    if let Some(cab) = d.cabinet {
        m.cabinet = match cab {
            CabinetDocument::Preset(name) => match name.as_str() {
                "suitcase-4x10" => Cabinet::Suitcase4x10.curve(),
                "twin" => Cabinet::Twin.curve(),
                "wurli-200a" => Cabinet::Wurli200a.curve(),
                "clavinet-d6" => Cabinet::ClavinetD6.curve(),
                "direct" => Cabinet::Direct.curve(),
                _ => return Err(format!("cabinet is {name:?}, not \"suitcase-4x10\", \"twin\", \"wurli-200a\", \"clavinet-d6\" or \"direct\"")),
            },
            CabinetDocument::Curve(c) => {
                let base = m.cabinet;
                let curve = CabinetCurve {
                    enabled: true,
                    hp_hz: match c.hp_hz {
                        Some(v) => within("cabinet.hpHz", v, 10.0, 1000.0)?,
                        None => base.hp_hz,
                    },
                    lp_hz: match c.lp_hz {
                        Some(v) => within("cabinet.lpHz", v, 500.0, 20000.0)?,
                        None => base.lp_hz,
                    },
                    body_hz: match c.body_hz {
                        Some(v) => within("cabinet.bodyHz", v, 20.0, 1000.0)?,
                        None => base.body_hz,
                    },
                    body_gain: match c.body_gain {
                        Some(v) => within("cabinet.bodyGain", v, -2.0, 2.0)?,
                        None => base.body_gain,
                    },
                    mid_lo_hz: match c.mid_lo_hz {
                        Some(v) => within("cabinet.midLoHz", v, 50.0, 8000.0)?,
                        None => base.mid_lo_hz,
                    },
                    mid_hi_hz: match c.mid_hi_hz {
                        Some(v) => within("cabinet.midHiHz", v, 100.0, 12000.0)?,
                        None => base.mid_hi_hz,
                    },
                    mid_gain: match c.mid_gain {
                        Some(v) => within("cabinet.midGain", v, -2.0, 2.0)?,
                        None => base.mid_gain,
                    },
                    pres_lo_hz: match c.pres_lo_hz {
                        Some(v) => within("cabinet.presLoHz", v, 200.0, 12000.0)?,
                        None => base.pres_lo_hz,
                    },
                    pres_hi_hz: match c.pres_hi_hz {
                        Some(v) => within("cabinet.presHiHz", v, 400.0, 18000.0)?,
                        None => base.pres_hi_hz,
                    },
                    pres_gain: match c.pres_gain {
                        Some(v) => within("cabinet.presGain", v, -2.0, 2.0)?,
                        None => base.pres_gain,
                    },
                };
                if curve.hp_hz >= curve.lp_hz {
                    return Err("cabinet.hpHz must be less than cabinet.lpHz".into());
                }
                if curve.mid_lo_hz >= curve.mid_hi_hz {
                    return Err("cabinet.midLoHz must be less than cabinet.midHiHz".into());
                }
                if curve.pres_lo_hz >= curve.pres_hi_hz {
                    return Err("cabinet.presLoHz must be less than cabinet.presHiHz".into());
                }
                curve
            }
        };
    }
    if let Some(tr) = d.tremolo {
        if let Some(shape) = tr.shape {
            m.tremolo_shape = match shape.as_str() {
                "optical-suitcase" => TremoloShape::OpticalSuitcase,
                "optical-reed" => TremoloShape::OpticalReed,
                "sine" => TremoloShape::Sine,
                "triangle" => TremoloShape::Triangle,
                "square" => TremoloShape::Square,
                _ => return Err(format!("tremolo.shape is {shape:?}, not \"optical-suitcase\", \"optical-reed\", \"sine\", \"triangle\" or \"square\"")),
            };
        }
        m.tremolo_stereo = tr.stereo;
    }
    if let Some(c) = d.clavinet {
        if let Some(pickup) = c.pickup {
            m.clavinet.pickup = match pickup.as_str() {
                "CB" => ClavinetPickup::Cb,
                "CA" => ClavinetPickup::Ca,
                "DB" => ClavinetPickup::Db,
                "DA" => ClavinetPickup::Da,
                _ => return Err(format!("clavinet.pickup is {pickup:?}, not \"CB\", \"CA\", \"DB\" or \"DA\"")),
            };
        }
        if let Some(r) = c.rocker {
            if let Some(v) = r.brilliant {
                m.clavinet.rocker.brilliant = v;
            }
            if let Some(v) = r.treble {
                m.clavinet.rocker.treble = v;
            }
            if let Some(v) = r.medium {
                m.clavinet.rocker.medium = v;
            }
            if let Some(v) = r.soft {
                m.clavinet.rocker.soft = v;
            }
        }
        if let Some(mute) = c.mute {
            m.clavinet.mute = within("clavinet.mute", mute, 0.0, 1.0)?;
        }
    }
    let voicing = if let Some(entries) = d.voicing {
        let mut table = Box::new([KeyVoicing::NEUTRAL; 128]);
        let mut seen = [false; 128];
        for entry in entries {
            if entry.key > 127 {
                return Err(format!("voicing.key is {}: 0 to 127", entry.key));
            }
            let idx = usize::from(entry.key);
            if seen[idx] {
                return Err(format!("voicing has duplicate key {}", entry.key));
            }
            seen[idx] = true;
            table[idx] = KeyVoicing {
                tune_cents: match entry.tune {
                    Some(v) => within("voicing.tune", v, -100.0, 100.0)?,
                    None => 0.0,
                },
                level_db: match entry.level {
                    Some(v) => within("voicing.level", v, -24.0, 24.0)?,
                    None => 0.0,
                },
                bell_db: match entry.bell {
                    Some(v) => within("voicing.bell", v, -24.0, 24.0)?,
                    None => 0.0,
                },
                bark_db: match entry.bark {
                    Some(v) => within("voicing.bark", v, -24.0, 24.0)?,
                    None => 0.0,
                },
            };
        }
        Some(table)
    } else {
        None
    };
    Ok(ParsedItem { id: d.info.id, source, model: m, notes, voicing })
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
    load_with_threshold(path, id, resolver, STREAM_THRESHOLD_BYTES)
}

/// Like [`load`], with an explicit decoded-PCM byte threshold above which long samples stream sustain tails from disk.
pub fn load_with_threshold(path: &Path, id: &str, resolver: &dyn SampleResolver, stream_threshold: u64) -> Result<(LoadedModel, Vec<AssetDep>), String> {
    let fail = |e: String| format!("{}: {e}", path.display());
    let text = read_text(path)?;
    let parsed = parse_item(&text).map_err(fail)?;
    if parsed.id != id {
        return Err(fail(format!("its id is {}, not {id}", parsed.id)));
    }
    let Some(notes) = &parsed.notes else {
        return Ok((LoadedModel { model: parsed.model, source: parsed.source, samples: None, voicing: parsed.voicing }, Vec::new()));
    };
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let (bank, deps) = load_samples(notes, dir, resolver, stream_threshold).map_err(fail)?;
    Ok((LoadedModel { model: parsed.model, source: parsed.source, samples: Some(bank), voicing: parsed.voicing }, deps))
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

/// Attack preload window (~250 ms, at least `HEAD_FRAMES` and the record's own preload window when starting at frame 0).
fn preload_frames(info: &RecordInfo, start: u32) -> u32 {
    let base = (info.rate / 4).max(HEAD_FRAMES);
    if start == 0 {
        base.max(info.window_frames)
    } else {
        base
    }
}

fn read_guarded(record: &Record, from: u32, count: u32, pre: u32, post: u32, decoder: &mut Decoder, hex: &str) -> Result<Arc<Vec<i16>>, String> {
    let c = record.info().channels as usize;
    let total = u64::from(pre) + u64::from(count) + u64::from(post);
    if total * c as u64 * 2 > MAX_PACK as u64 {
        return Err(format!("sample {hex}: too long to keep in memory"));
    }
    let mut buf = vec![0i16; total as usize * c];
    let dst = &mut buf[pre as usize * c..][..count as usize * c];
    record.read(from, dst, decoder).map_err(|e| format!("sample {hex}: {e}"))?;
    Ok(Arc::new(buf))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ViewKey {
    record: usize,
    start: u32,
    end: u32,
    loop_start: u32,
    loop_end: u32,
    looped: bool,
}

fn load_samples(spec: &NotesSpec, dir: &Path, resolver: &dyn SampleResolver, stream_threshold: u64) -> Result<(SampleBank, Vec<AssetDep>), String> {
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

    // Collect unique samples referenced by the waveform's key banks.
    let mut sample_map: BTreeMap<[u8; 32], usize> = BTreeMap::new();
    let mut sample_ids: Vec<[u8; 32]> = Vec::new();
    let mut raw_banks = Vec::with_capacity(wf.banks());
    for i in 0..wf.banks() {
        let Some(bank) = wf.bank(i) else { continue };
        let Some(sid) = wf.samples().get(usize::from(bank.sample)).copied() else {
            return Err("waveform bank references missing sample index".into());
        };
        let rec_idx = match sample_map.get(&sid) {
            Some(&idx) => idx,
            None => {
                let idx = sample_ids.len();
                sample_map.insert(sid, idx);
                sample_ids.push(sid);
                idx
            }
        };
        raw_banks.push((bank, rec_idx));
    }

    // Resolve and check every referenced sample record (header + frame table only, no PCM decoded yet).
    let mut local_packs: Option<HashMap<[u8; 32], Found>> = None;
    let mut records: Vec<(Record, String)> = Vec::with_capacity(sample_ids.len());
    let mut total_decoded_bytes: u64 = 0;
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
        total_decoded_bytes = total_decoded_bytes.saturating_add(u64::from(info.frames) * u64::from(info.channels) * 2);
        deps.push(AssetDep { path: format!("sample:{hex}"), sha256: hex.clone() });
        records.push((record, hex));
    }

    // Small banks (<= 64 MiB decoded PCM) stay 100% RAM-resident with zero disk-thread wakeups.
    let whole_bank = total_decoded_bytes <= stream_threshold;
    let mut decoder = Decoder::new();
    let mut view_map: BTreeMap<ViewKey, u16> = BTreeMap::new();
    let mut samples: Vec<SampleView> = Vec::new();
    let mut regions = Vec::with_capacity(raw_banks.len());

    for (bank, rec_idx) in raw_banks {
        let (record, hex) = &records[rec_idx];
        let info = record.info();
        let start = bank.start;
        let end = if bank.end == 0 { info.frames } else { bank.end };
        if start >= end || end > info.frames {
            return Err(format!("sample {hex}: region start..end ({start}..{end}) lies outside 0..{}", info.frames));
        }
        let frames = end - start;
        let looped = (bank.loop_mode != 0).then_some(Loop { start: bank.loop_start, end: bank.loop_end }).filter(|l| l.start < l.end && l.end <= frames);
        let key =
            ViewKey { record: rec_idx, start, end, loop_start: looped.map_or(0, |l| l.start), loop_end: looped.map_or(0, |l| l.end), looped: looped.is_some() };
        let view_idx = match view_map.get(&key) {
            Some(&idx) => idx,
            None => {
                let idx = u16::try_from(samples.len()).map_err(|_| "too many sample views in model".to_owned())?;
                let preload = preload_frames(info, start);
                let streams = !whole_bank && matches!(info.block_size, 256 | 512 | 1024) && frames > preload;
                let view = if !streams {
                    let data = read_guarded(record, start, frames, GUARD_PRE, GUARD_POST, &mut decoder, hex)?;
                    let view = SampleView::new(data, frames, frames, info.channels as u8, info.rate as f32).map_err(|e| format!("sample {hex}: {e}"))?;
                    match looped {
                        Some(l) => view.with_loop(l, None).map_err(|e| format!("sample {hex}: {e}"))?,
                        None => view,
                    }
                } else {
                    let head = preload;
                    let data = read_guarded(record, start, head, GUARD_PRE, OVERREAD, &mut decoder, hex)?;
                    let view = SampleView::new(data, frames, head, info.channels as u8, info.rate as f32).map_err(|e| format!("sample {hex}: {e}"))?;
                    let make_stream = |stop, stream_loop, tail| Arc::new(Frames { record: record.clone(), start, head, stop, looped: stream_loop, tail });
                    match looped {
                        Some(l) if l.end <= head => view.with_loop(l, None).map_err(|e| format!("sample {hex}: {e}"))?,
                        Some(l) if l.end - l.start <= MAX_LOOP_BODY => {
                            let body = read_guarded(record, start + l.start, l.end - l.start, 0, OVERREAD, &mut decoder, hex)?;
                            let view = view.with_loop(l, Some(body)).map_err(|e| format!("sample {hex}: {e}"))?;
                            if l.start > head {
                                view.with_stream(make_stream(l.start, None, false))
                            } else {
                                view
                            }
                        }
                        Some(l) => {
                            let view = view.with_loop(l, None).map_err(|e| format!("sample {hex}: {e}"))?;
                            view.with_stream(make_stream(l.end, Some(l), false))
                        }
                        None => view.with_stream(make_stream(frames, None, true)),
                    }
                };
                view.check().map_err(|e| format!("sample {hex}: {e}"))?;
                view_map.insert(key, idx);
                samples.push(view);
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
            start: 0,
            end: frames,
            loop_start: looped.map_or(0, |l| l.start),
            loop_end: looped.map_or(0, |l| l.end),
            looped: looped.is_some(),
            sample: view_idx,
        });
    }

    Ok((SampleBank { samples, regions, level: spec.level }, deps))
}
