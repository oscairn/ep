# Oscairn EP

> **Status: Planned** — Oscairn EP is currently in design and planning. Follow progress on the [roadmap issue](https://github.com/oscairn/ep/issues/1).

Oscairn EP (`org.oscairn.ep`) is a planned physically modeled and sampled electric piano instrument covering tine, reed, and clavinet sounds for Oscairn.

## What it will do

Oscairn EP is being designed for the core electromechanical keyboard sounds of funk, soul, jazz, R&B, pop, and rock:

- **Tine electric pianos** — bell-like warmth, dynamic bark when played hard, and stereo tremolo/vibrato character.
- **Reed electric pianos** — woody midrange bite and expressive overdrive response.
- **Clavinet** — percussive, funky plucked-string attack with pickup and filter switching.

## How it will work

Oscairn EP will combine real-time physical modeling of electromechanical tone generators with optional sampled and hybrid instruments:

- **Physical modeling core** — models tine, reed, and plucked-string mechanics, pickup geometry, and dynamic bark in real time with zero sample downloads required.
- **Sampled & hybrid support** — supports sampled and hybrid electric piano packages alongside the physical engine, pairing cleanly with Oscairn Effects (such as amp chains, tremolo, chorus, and phaser).

## Models & customization

Oscairn EP will ship with a built-in **Oscairn** physical-modeling default so it works out of the box with no extra downloads.

Additional tine, reed, and clavinet instruments — modeled, hybrid, or sampled — will install as RFC 0052 model packages under `Items/org.oscairn.ep.model/`.

## Further reading

- [Design & roadmap (GitHub Issue #1)](https://github.com/oscairn/ep/issues/1) — architecture notes and implementation milestones.
- [Repository README](../README.md) — project overview and license details.
