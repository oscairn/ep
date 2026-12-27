# Models

A model is an electric piano as data: a library item of the type `org.oscairn.ep.model`
([RFC 0052](https://github.com/oscairn/oscairn/blob/main/docs/rfcs/0052-models-as-library-items.md)), declared in
[`Types/org.oscairn.ep/model.json`](../Types/org.oscairn.ep/model.json). It installs as
`Items/org.oscairn.ep.model/<name>.oep-model/model.json` and is chosen with the item picker on the Tone page. The
built-in model of each Type, **Oscairn**, is compiled in and needs no item.

```json
{
  "format": "org.oscairn.ep.model",
  "version": 1,
  "info": { "id": "com.example.ep.glass-tines", "name": "Glass Tines", "fits": { "type": 0 } },
  "source": "modeled",
  "modes": [
    { "ratio": 1.0, "level": 1.0, "decay": 1.0 },
    { "ratio": 6.4, "level": 0.2, "decay": 0.4 },
    { "ratio": 18.1, "level": 0.08, "decay": 0.2 }
  ],
  "decay": [18.0, 3.0],
  "contact": 0.4,
  "reach": 0.8,
  "offset": 0.5,
  "corner": 0.0,
  "damper": 0.15,
  "thump": { "level": 0.04, "hz": 90.0, "decay": 0.08, "noise": 800.0 },
  "attack": { "thudLevel": 0.016, "thudHz": 190.0, "thudDecay": 0.02, "clickLevel": 0.026, "clickLoHz": 900.0, "clickHiHz": 2200.0, "clickDecay": 0.008 },
  "cabinet": "suitcase-4x10",
  "tremolo": { "shape": "optical-suitcase", "stereo": true },
  "voicing": [
    { "key": 60, "tune": 0.5, "level": 0.0, "bell": 1.0, "bark": -0.5 }
  ],
  "level": 0.25
}
```

The values show the format; they are no real instrument's.

| Field | Range | What it is |
| --- | --- | --- |
| `info.fits.type` | 0, 1, 2 | The Type it is for: Tine, Reed or Clavinet. The picker shows it for that Type only |
| `source` | `modeled`, `hybrid`, `sampled` | `modeled` runs physical modes only; `hybrid` layers `.owf`/`.osp` recordings (either short one-shot onset attack residuals or full sustain samples) with the physical modes through the preamp/cabinet/tremolo/damper; `sampled` plays `.owf`/`.osp` recordings directly through the preamp/cabinet/tremolo/damper |
| `notes.waveform` | 64-hex id or relative `.owf` path | Required for `hybrid` and `sampled`, refused for `modeled`. Maps keys and velocities to `.osp` samples |
| `notes.level` | 0 to 4 | Optional gain of the sampled layer (default 1.0) |
| `modes` | 1 to 24 | The vibrating part's modes, the note itself first (`ratio` 1, `level` 1) |
| `modes[].ratio` | 0.1 to 200 | The mode's frequency over the note's |
| `modes[].level` | -4 to 4 | How far an ideal impulse moves it, over the first mode |
| `modes[].decay` | 0.001 to 4 | Its decay time over the note's |
| `decay` | 0.05 to 60 | The note's decay time to -60 dB, seconds, at the lowest and the highest key of 88 |
| `contact` | 0.05 to 10 | How long the hammer touches at middle C and full velocity, ms |
| `reach` | 0.01 to 4 | How far a full strike at middle C moves the part, in pickup widths: more barks sooner |
| `offset` | 0 to 4 | Where the part rests beside the pickup's axis, in pickup widths; near 0 the octave takes over |
| `corner` | 0 to 5000 | 0: a magnetic pickup. Else an electrostatic one and its low cut, Hz |
| `damper` | 0.01 to 5 | The damped decay time to -60 dB, seconds |
| `thump` | | Key-off damper landing: `level` (0 to 1), pitch `hz` (20 to 2000), `decay` (0.005 to 1 s) and felt high cut `noise` (20 to 10000 Hz) |
| `attack` | | Key-on mechanical impact (all sub-fields optional): `thudLevel` (0 to 1), `thudHz` (20 to 2000), `thudDecay` (0.002 to 0.5 s), `clickLevel` (0 to 1), `clickLoHz` (50 to 12000), `clickHiHz` (100 to 18000, > `clickLoHz`), `clickDecay` (0.001 to 0.2 s) |
| `cabinet` | preset name or curve object | Preamp/speaker cabinet voicing: either a named preset (`suitcase-4x10`, `twin`, `wurli-200a`, `clavinet-d6`, `direct`) or an explicit curve object with optional `hpHz` (10 to 1000), `lpHz` (500 to 20000, > `hpHz`), `bodyHz` (20 to 1000), `bodyGain` (-2 to 2), `midLoHz` (50 to 8000), `midHiHz` (100 to 12000, > `midLoHz`), `midGain` (-2 to 2), `presLoHz` (200 to 12000), `presHiHz` (400 to 18000, > `presLoHz`), `presGain` (-2 to 2) |
| `tremolo` | | Tremolo configuration: `shape` (`optical-suitcase`, `optical-reed`, `sine`, `triangle`, `square`) and optional `stereo` (`true` for stereo autopan, `false` for mono tremolo) |
| `clavinet` | | Clavinet D6 hardware defaults: `pickup` (`CB`, `CA`, `DB`, `DA`), `rocker` (`brilliant`, `treble`, `medium`, `soft` booleans), and `mute` (0 to 1 yarn mute bar damping) |
| `voicing` | array of `{ key, tune?, level?, bell?, bark? }` | Optional per-key voicing table: unique MIDI `key` (0 to 127), `tune` (-100 to 100 cents), `level` (-24 to 24 dB), `bell` (-24 to 24 dB), `bark` (-24 to 24 dB) |
| `level` | 0 to 4 | The gain of all its notes |

Every field after `source` may be left out and is then the built-in model's of that Type. An unknown field, a value out
of range or a file over 64 KiB is refused, with the reason, and the model that was playing stays.

A saved state names the item by id and content hash. If it is not installed, the built-in model plays and the state goes
on naming it.
