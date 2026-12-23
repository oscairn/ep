// SPDX-License-Identifier: AGPL-3.0-or-later
//! Model items (RFC 0052): the document of an installed electric piano, `docs/models.md`. A file is outside input: its
//! size, every field and every range are checked before the engine sees a value.

use oscairn_ep_core::{Kind, Mode, Model, Thump, MODES};
use serde::Deserialize;
use std::io::Read;
use std::path::Path;

/// The item type, and its document's `format`.
pub const TYPE: &str = "org.oscairn.ep.model";
/// The newest document version this build reads.
pub const VERSION: u32 = 1;
const MAX_BYTES: u64 = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    format: String,
    version: u32,
    info: Info,
    source: String,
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

/// A document's id and model.
pub fn parse(text: &str) -> Result<(String, Model), String> {
    // The format and version first: a newer document may have fields this build does not know.
    let head: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if head["format"] != TYPE {
        return Err(format!("not an electric piano model (its format is not {TYPE})"));
    }
    if head["version"] != VERSION {
        return Err(format!("version {} is not one this plugin reads ({VERSION})", head["version"]));
    }
    if matches!(head["source"].as_str(), Some("hybrid" | "sampled")) {
        return Err("models with samples need a newer version of this plugin".into());
    }
    let d: Document = serde_json::from_str(text).map_err(|e| e.to_string())?;
    debug_assert!(d.format == TYPE && d.version == VERSION);
    if d.source != "modeled" {
        return Err(format!("source is {:?}, not \"modeled\"", d.source));
    }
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
    Ok((d.info.id, m))
}

/// Reads an installed item's document, which must have the id the host gave.
pub fn read(path: &Path, id: &str) -> Result<Model, String> {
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
    let (named, model) = parse(&text).map_err(fail)?;
    if named != id {
        return Err(fail(format!("its id is {named}, not {id}")));
    }
    Ok(model)
}
