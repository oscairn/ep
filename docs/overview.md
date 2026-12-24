# Oscairn EP

> **Status: in development.** The physical model plays all three Types. Nothing is released yet, and it has not been measured or played on hardware. Follow progress on the [roadmap issue](https://github.com/oscairn/ep/issues/1).

Oscairn EP (`org.oscairn.ep`) is a physically modeled electric piano for Oscairn. It needs no samples.

## The three Types

- **Tine**: a struck rod beside a tone bar, heard by a magnetic pickup. Bell at the attack, bark when played hard.
- **Reed**: a struck steel reed, heard by an electrostatic pickup. Hollow when soft, biting when hard, and shorter.
- **Clavinet**: a short string struck at its end. Bright and percussive.

## The pages

- **Tone**: the Type and its model, Bell (the upper modes), Hardness (of the hammer), Decay, Velocity (how much it matters), Level and Polyphony. All but Level and Polyphony apply from the next note.
- **Pickup**: Distance (closer barks more) and Symmetry (at 0 the pickup is centered on the tine and hears the octave). Both can be moved while notes sound.
- **Damper**: how fast the damper stops a note, and how loud it lands.
- **Preamp**: Drive, Bass and Treble, and a tremolo that pans (Stereo) or pulses (Mono).

The sustain pedal is continuous: half pressed, the dampers rest lightly, and pressing it again catches what still sounds.

## How it works

A key throws a hammer at a few damped modes of vibration. A faster hammer touches for less time, which is what brings the upper modes out. How far the part moves goes through its pickup's curve, one for each note and read at twice the sample rate, so a hard strike barks and a chord does not smear. A repeated note strikes the part as it is then moving.

The output stays under full scale: a limiter holds its peaks at -1 dBFS, and what passes before it catches up bends smoothly below 0 dBFS. A note at the default Level stays under -1 dBFS and is left alone, as are most small chords; a big chord comes through at about that ceiling, held down rather than clipped.

It is a model of the kind of instrument, not a copy of one: the hammer's push has a fixed shape, the built-in modes come from beam and string theory, and the other built-in values are starting points: not measured from any instrument, and not yet tuned by ear.

## Models

Other electric pianos install as library items and are chosen on the Tone page: [Models](models.md). This version reads modeled ones; hybrid and sampled ones are planned.
