#!/usr/bin/env python3
"""Generates the Seedfall Orbit sound effects procedurally.

Every sound is synthesised from oscillators, filtered noise and envelopes,
so the project ships no third-party audio. Run from anywhere:

    python3 projects/orbit/tools/gen_sfx.py

The output is deterministic (fixed noise seed) and written as 16-bit mono
WAV files into ``projects/orbit/assets/audio``.
"""

import math
import os
import random
import struct
import wave

RATE = 44100
OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "assets", "audio")


def write(name, samples):
    """Normalises ``samples`` (floats) and writes them as a WAV file."""
    peak = max(1e-9, max(abs(s) for s in samples))
    gain = 0.89 / peak
    path = os.path.join(OUT, name)
    with wave.open(path, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        frames = b"".join(
            struct.pack("<h", int(max(-1.0, min(1.0, s * gain)) * 32767)) for s in samples
        )
        w.writeframes(frames)
    print(f"wrote {os.path.normpath(path)} ({len(samples) / RATE:.2f} s)")


def env(t, attack, decay):
    """Attack/exponential-decay envelope."""
    if t < attack:
        return t / attack
    return math.exp(-(t - attack) / decay)


def lowpass(samples, alpha):
    out, y = [], 0.0
    for s in samples:
        y += alpha * (s - y)
        out.append(y)
    return out


def noise(n, rng):
    return [rng.uniform(-1.0, 1.0) for _ in range(n)]


def launch(rng):
    """A soft pneumatic 'thwump' with a rising whistle."""
    n = int(RATE * 0.7)
    hiss = lowpass(noise(n, rng), 0.25)
    out = []
    phase = 0.0
    for i in range(n):
        t = i / RATE
        f = 180 + 900 * (t / 0.7) ** 0.6
        phase += 2 * math.pi * f / RATE
        thump = math.sin(2 * math.pi * 70 * t) * env(t, 0.004, 0.08)
        whistle = math.sin(phase) * 0.25 * env(t, 0.05, 0.25)
        out.append(thump + whistle + hiss[i] * 0.5 * env(t, 0.01, 0.12))
    return out


def grow(rng):
    """A rising arpeggio of bell partials: life taking root."""
    n = int(RATE * 2.2)
    notes = [523.25, 659.25, 783.99, 1046.5, 1318.5]
    out = [0.0] * n
    for k, f in enumerate(notes):
        start = int(k * 0.16 * RATE)
        for i in range(start, n):
            t = (i - start) / RATE
            e = env(t, 0.006, 0.55)
            s = math.sin(2 * math.pi * f * t) + 0.35 * math.sin(2 * math.pi * f * 2.76 * t) * math.exp(-t * 6)
            out[i] += s * e * 0.5
    return out


def burn(rng):
    """Crackling roar: filtered noise bursts with a falling rumble."""
    n = int(RATE * 1.1)
    base = lowpass(noise(n, rng), 0.08)
    out = []
    for i in range(n):
        t = i / RATE
        crackle = rng.uniform(-1, 1) if rng.random() < 0.02 * math.exp(-t * 2) else 0.0
        rumble = math.sin(2 * math.pi * (90 - 50 * t) * t)
        out.append((base[i] * 2.5 + crackle * 0.8 + rumble * 0.4) * env(t, 0.01, 0.35))
    return out


def splat(rng):
    """A short dull thud for pods that smash into the wrong world."""
    n = int(RATE * 0.4)
    nz = lowpass(noise(n, rng), 0.05)
    return [
        (math.sin(2 * math.pi * (120 - 80 * (i / n)) * i / RATE) + nz[i] * 1.5) * env(i / RATE, 0.003, 0.07)
        for i in range(n)
    ]


def win(rng):
    """A warm major chord swell."""
    n = int(RATE * 3.0)
    chord = [261.63, 329.63, 392.0, 523.25, 659.25]
    out = []
    for i in range(n):
        t = i / RATE
        e = min(1.0, t / 0.4) * math.exp(-max(0.0, t - 0.6) / 1.0)
        s = sum(math.sin(2 * math.pi * f * t + k) * (1.0 / (k + 1)) for k, f in enumerate(chord))
        s += 0.2 * math.sin(2 * math.pi * 1046.5 * t) * math.exp(-t * 2)
        out.append(s * e)
    return out


def lose(rng):
    """A descending minor motif."""
    n = int(RATE * 1.8)
    notes = [(392.0, 0.0), (311.13, 0.35), (261.63, 0.7)]
    out = [0.0] * n
    for f, at in notes:
        start = int(at * RATE)
        for i in range(start, n):
            t = (i - start) / RATE
            out[i] += (math.sin(2 * math.pi * f * t) + 0.3 * math.sin(4 * math.pi * f * t)) * env(t, 0.01, 0.5)
    return out


def ambient(rng):
    """A seamless 8 s drone loop (all partials complete whole cycles)."""
    seconds = 8
    n = RATE * seconds
    # Frequencies chosen as multiples of 1/seconds so the loop is seamless.
    partials = [(55.0, 1.0), (82.5, 0.5), (110.0, 0.35), (165.0, 0.18), (220.125, 0.1)]
    out = []
    for i in range(n):
        t = i / RATE
        s = 0.0
        for k, (f, a) in enumerate(partials):
            wobble = 1.0 + 0.3 * math.sin(2 * math.pi * (k + 1) * t / seconds)
            s += math.sin(2 * math.pi * f * t + k * 1.3) * a * wobble
        out.append(s)
    return out


def click(rng):
    """UI blip."""
    n = int(RATE * 0.08)
    return [math.sin(2 * math.pi * 1200 * i / RATE) * env(i / RATE, 0.001, 0.02) for i in range(n)]


def main():
    os.makedirs(OUT, exist_ok=True)
    rng = random.Random(1234)
    for name, fn in [
        ("launch.wav", launch),
        ("grow.wav", grow),
        ("burn.wav", burn),
        ("splat.wav", splat),
        ("win.wav", win),
        ("lose.wav", lose),
        ("ambient.wav", ambient),
        ("click.wav", click),
    ]:
        write(name, fn(rng))


if __name__ == "__main__":
    main()
