#!/usr/bin/env python3
"""Procedurally synthesizes the Lumen Swarm sound effects.

Run from anywhere:  python3 projects/swarm/tools/gen_sfx.py
Writes 16-bit mono WAV files into projects/swarm/assets/audio/. Only the
Python standard library is used and the random generator is seeded, so the
output is byte-for-byte reproducible.
"""

import math
import os
import random
import struct
import wave

RATE = 22050
OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "assets", "audio")
rng = random.Random(1234)


def write(name, samples):
    os.makedirs(OUT, exist_ok=True)
    peak = max(1e-9, max(abs(s) for s in samples))
    scale = 0.89 / peak
    path = os.path.join(OUT, name)
    with wave.open(path, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(b"".join(struct.pack("<h", int(max(-1.0, min(1.0, s * scale)) * 32767)) for s in samples))
    print(f"wrote {path} ({len(samples) / RATE:.2f}s)")


def env_adsr(i, n, attack, release):
    t = i / RATE
    total = n / RATE
    a = min(1.0, t / attack) if attack > 0 else 1.0
    r = min(1.0, (total - t) / release) if release > 0 else 1.0
    return max(0.0, min(a, r))


def ambient():
    """Seamless 8 s night loop: two detuned drones, wind noise, crickets."""
    n = RATE * 8
    out = []
    lp = 0.0
    for i in range(n):
        t = i / RATE
        # Frequencies are whole multiples of 1/8 Hz so the loop is seamless.
        drone = 0.30 * math.sin(2 * math.pi * 55.0 * t) + 0.22 * math.sin(2 * math.pi * 82.5 * t + 0.6 * math.sin(2 * math.pi * 0.25 * t))
        drone += 0.10 * math.sin(2 * math.pi * 110.125 * t)
        lp += 0.02 * (rng.uniform(-1, 1) - lp)
        wind = lp * (0.6 + 0.4 * math.sin(2 * math.pi * 0.125 * t))
        out.append(drone * 0.6 + wind * 1.4)
    # Crickets: short 4.2 kHz chirp trains at fixed times inside the loop.
    for start in (0.7, 2.3, 3.1, 5.2, 6.6):
        for k in range(4):
            s0 = int((start + k * 0.06) * RATE)
            for j in range(int(0.03 * RATE)):
                idx = (s0 + j) % n
                e = math.sin(math.pi * j / (0.03 * RATE))
                out[idx] += 0.12 * e * math.sin(2 * math.pi * 4200 * j / RATE)
    return out


def hit():
    """A dark, crunchy zap: falling sine plus filtered noise burst."""
    n = int(RATE * 0.35)
    out = []
    lp = 0.0
    phase = 0.0
    for i in range(n):
        t = i / RATE
        f = 320 * math.exp(-t * 9) + 60
        phase += 2 * math.pi * f / RATE
        lp += 0.3 * (rng.uniform(-1, 1) - lp)
        e = math.exp(-t * 12)
        out.append((0.7 * math.sin(phase) + 0.5 * lp) * e)
    return out


def relight():
    """Bright rising arpeggio with shimmer (a tower grows)."""
    notes = [523.25, 659.25, 783.99, 1046.5]
    n = int(RATE * 1.4)
    out = [0.0] * n
    for k, f in enumerate(notes):
        s0 = int(k * 0.12 * RATE)
        for j in range(n - s0):
            t = j / RATE
            e = math.exp(-t * 3.2) * min(1.0, t / 0.01)
            v = math.sin(2 * math.pi * f * t) + 0.3 * math.sin(2 * math.pi * f * 2.01 * t)
            out[s0 + j] += 0.25 * e * v
    return out


def spawn():
    """Soft twinkle: two quick high sine pings."""
    n = int(RATE * 0.4)
    out = []
    for i in range(n):
        t = i / RATE
        a = math.sin(2 * math.pi * 1567.98 * t) * math.exp(-t * 14)
        b = math.sin(2 * math.pi * 2093.0 * max(0.0, t - 0.08)) * math.exp(-max(0.0, t - 0.08) * 14) * (t > 0.08)
        out.append(0.5 * a + 0.4 * b)
    return out


def wave_warning():
    """Low two-tone horn announcing a wave."""
    n = int(RATE * 1.6)
    out = []
    for i in range(n):
        t = i / RATE
        f = 98.0 if t < 0.8 else 92.5
        v = sum(math.sin(2 * math.pi * f * h * t) / h for h in (1, 2, 3, 4, 5))
        out.append(v * env_adsr(i, n, 0.15, 0.4) * (0.7 + 0.3 * math.sin(2 * math.pi * 5 * t)))
    return out


def dimmed():
    """A tower losing light: descending filtered tone."""
    n = int(RATE * 0.9)
    out = []
    phase = 0.0
    for i in range(n):
        t = i / RATE
        f = 440 * math.exp(-t * 2.2)
        phase += 2 * math.pi * f / RATE
        out.append((math.sin(phase) + 0.4 * math.sin(phase * 1.5)) * env_adsr(i, n, 0.01, 0.4))
    return out


def chord(freqs, seconds, rise):
    n = int(RATE * seconds)
    out = []
    for i in range(n):
        t = i / RATE
        v = sum(math.sin(2 * math.pi * f * t * (1 + rise * t)) for f in freqs) / len(freqs)
        out.append(v * env_adsr(i, n, 0.3, 0.8))
    return out


def main():
    write("ambient.wav", ambient())
    write("hit.wav", hit())
    write("relight.wav", relight())
    write("spawn.wav", spawn())
    write("wave.wav", wave_warning())
    write("dim.wav", dimmed())
    write("dawn.wav", chord([261.63, 329.63, 392.0, 523.25], 2.5, 0.01))
    write("win.wav", chord([392.0, 493.88, 587.33, 783.99], 3.0, 0.0))
    write("lose.wav", chord([130.81, 155.56, 185.0], 3.0, -0.03))


if __name__ == "__main__":
    main()
