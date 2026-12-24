# Oscairn EP (`org.oscairn.ep`)

A physically modeled and sampled electric piano (tine, reed, clavinet) CLAP instrument for the [Oscairn](https://oscairn.org) synth platform.

- **Plugin ID**: `org.oscairn.ep`
- **Built-in default model**: `Oscairn` (pure physical modeling, zero sample download required)
- **Additional EP models**: installed via RFC 0052 model packages (`Items/org.oscairn.ep.model/`), supporting modeled, hybrid, and sampled electric pianos.
  This version reads modeled ones ([docs/models.md](docs/models.md)).
- **What it plays and how**: [docs/overview.md](docs/overview.md)
- **Design & roadmap**: tracked in [oscairn/ep#1](https://github.com/oscairn/ep/issues/1) (split from [oscairn/piano#1](https://github.com/oscairn/piano/issues/1)).

## Building

```sh
cargo test --workspace
cargo build --release -p oscairn-ep   # target/release/liboscairn_ep.{so,dylib} or oscairn_ep.dll: rename to oscairn-ep.clap
python3 tools/release/init_library.py oscairn-ep.clap oscairn-ep-init.olib
cargo run --release -p oscairn-ep-core --example bench   # µs a 128-frame block at 0 to 256 voices, and chord peaks in dBFS
```

- `crates/ep-core`: the physical model, `no_std`, with no allocation.
- `crates/ep-clap`: the CLAP plugin, on the Oscairn plugin SDK.
- `Layouts/`, `Types/`: the plugin's screen and its model item type.

## License

GNU Affero General Public License v3.0 — see [LICENSE](LICENSE).
