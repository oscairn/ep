# Saved test states

Saved states of Oscairn EP (plugin id `org.oscairn.ep`), one folder per published version,
each written by that version's CLAP `state.save` implementation. `cargo test` loads every `.state`
file under `tests/states/` through the plugin's CLAP entry points (`saved_test_states_open_and_sound`):
each must open cleanly, round-trip through `state.save`, and render finite, non-silent audio.
The `oscairn/packages` `state-check` job plays these same files against published builds.

## Versions covered

- `0.1.0`: initial release (built-in Oscairn Tine, Reed, and Clavinet models; `oscairn-plugin` CLAP state).
- `0.2.0`: tuned Tine/Reed voicing and key-off damper thump (same CLAP state format and parameter layout as `0.1.0`).
- `0.3.0`: sampled and hybrid models, pitch bend, sostenuto and 256 voices.
- `0.3.1`: output limiter at the end of the preamp (same CLAP state format and parameter layout as `0.3.0`).
- `0.4.0`: multi-maker physical modeling, Clavinet D6 controls, Cabinet and Tremolo Shape parameters.
- `0.4.1`: responsive EP Overview Slint widget and compact layout (same CLAP state format as `0.4.0`).
- `0.4.2`: smooth Preamp & Cab and Tremolo curves and Drag touch-area fix (same CLAP state format as `0.4.0`).
- `0.5.0`: `oscairn/samplepack` disk streaming and CC 123 sustain release fix (same CLAP state format as `0.4.0`).
- `0.5.1`: per-sample streaming, configurable 64-ring pool, and ring-aware voice stealing (same CLAP state format as `0.4.0`).
- `0.5.2`: `oscairn/samplepack@ff5e3888` `OSCAIRN_MAX_STREAM_RINGS=0` uncapped ring pool (same CLAP state format as `0.4.0`).
- `0.5.3`: deep audit pass 1 RT/state/edge-SR hardening and `oscairn/samplepack@97a69d1` (same CLAP state format as `0.4.0`).
- `0.5.4`: deep audit pass 2 hardening and `oscairn/samplepack@d18e3b8` (same CLAP state format as `0.4.0`).
- `0.5.5`: widget focus stop geometry fixes (same CLAP state format as `0.4.0`).

## The files

- `default-tine.state`: fresh instance at defaults (Tine / Rhodes).
- `reed-bark.state`: Reed (Wurlitzer) with increased hardness (`0.75`), bell (`0.4`), and closer pickup (`0.3`).
- `clavinet-bright.state`: Clavinet with bright attack (`hardness=0.8`, `bell=0.85`, `decay=0.35`).

## Regenerating 0.1.0 states

```sh
cargo test --test plugin generate_0_1_0_states -- --ignored
```
