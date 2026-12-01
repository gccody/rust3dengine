#!/usr/bin/env python3
"""Generates every sound effect of Apex Drift procedurally (stdlib only).

Run from anywhere:  python3 projects/racer/tools/gen_audio.py
Writes 16-bit mono WAV files into projects/racer/assets/audio/.

Loops (engine, tires, wind) contain an integer number of cycles of every
tonal component and cross-fade their noise, so they loop without clicks.
The engine loop is pitched at runtime with `audio.set_pitch`.
"""

import math
import os
import random
import struct
import wave

RATE = 22050
OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "assets", "audio")
rng = random.Random(1234)


def write(name, samples, gain=0.8):
    peak = max(1e-9, max(abs(s) for s in samples))
    scale = gain / peak
    path = os.path.join(OUT, name)
    with wave.open(path, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(b"".join(struct.pack("<h", int(max(-1.0, min(1.0, s * scale)) * 32000)) for s in samples))
    print("wrote", os.path.normpath(path), f"{len(samples) / RATE:.2f}s")


def lowpass(samples, cutoff):
    a = 1.0 - math.exp(-2.0 * math.pi * cutoff / RATE)
    y = 0.0
    out = []
    for s in samples:
        y += a * (s - y)
        out.append(y)
    return out


def bandpass(samples, center, q):
    # RBJ biquad band-pass (constant 0 dB peak gain).
    w0 = 2 * math.pi * center / RATE
    alpha = math.sin(w0) / (2 * q)
    b0, b1, b2 = alpha, 0.0, -alpha
    a0, a1, a2 = 1 + alpha, -2 * math.cos(w0), 1 - alpha
    x1 = x2 = y1 = y2 = 0.0
    out = []
    for x in samples:
        y = (b0 * x + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2) / a0
        x2, x1, y2, y1 = x1, x, y1, y
        out.append(y)
    return out


def noise(n):
    return [rng.uniform(-1, 1) for _ in range(n)]


def crossfade_loop(samples, fade):
    """Makes a buffer loop seamlessly by blending its tail into its head."""
    n = len(samples) - fade
    out = samples[:n]
    for i in range(fade):
        t = i / fade
        out[i] = out[i] * t + samples[n + i] * (1 - t)
    return out


def envelope(n, attack, release):
    a, r = int(attack * RATE), int(release * RATE)
    env = []
    for i in range(n):
        e = 1.0
        if i < a:
            e = i / max(1, a)
        if i > n - r:
            e = min(e, (n - i) / max(1, r))
        env.append(e)
    return env


def engine_loop():
    # 1 s at f0 = 80 Hz: every harmonic and the 40 Hz firing modulation
    # complete whole cycles, so the loop is seamless.
    n = RATE
    f0 = 80.0
    phases = [rng.uniform(0, math.tau) for _ in range(16)]
    rough = lowpass(noise(n + 2000), 400)
    out = []
    for i in range(n + 2000):
        t = i / RATE
        s = 0.0
        for k in range(1, 15):
            amp = 1.0 / k if k % 2 else 0.6 / k
            s += amp * math.sin(math.tau * k * f0 * t + phases[k])
        firing = 1.0 + 0.35 * math.sin(math.tau * f0 * 0.5 * t)
        out.append(math.tanh(1.6 * s * firing) + 0.35 * rough[i])
    write("engine_loop.wav", crossfade_loop(out, 2000), 0.7)


def tire_loop():
    n = RATE + 3000
    raw = noise(n)
    hiss = bandpass(raw, 1300, 3.0)
    out = []
    for i in range(n):
        t = i / RATE
        squeal = 0.5 * math.sin(math.tau * 1000 * t + 4.0 * math.sin(math.tau * 7 * t))
        out.append(hiss[i] * 2.5 + squeal * 0.35)
    write("tire_screech.wav", crossfade_loop(out, 3000), 0.6)


def wind_loop():
    n = RATE * 2 + 4000
    w = lowpass(bandpass(noise(n), 500, 0.7), 1200)
    write("wind_loop.wav", crossfade_loop(w, 4000), 0.5)


def boost():
    n = int(1.1 * RATE)
    raw = noise(n)
    out = []
    y1 = y2 = 0.0
    env = envelope(n, 0.04, 0.6)
    # Sweeping band-pass: recompute coefficients every block.
    block = 64
    x1 = x2 = 0.0
    for i in range(n):
        if i % block == 0:
            center = 300 + 2500 * (i / n) ** 0.7
            w0 = 2 * math.pi * center / RATE
            alpha = math.sin(w0) / (2 * 1.5)
            b0, b2 = alpha, -alpha
            a0, a1, a2 = 1 + alpha, -2 * math.cos(w0), 1 - alpha
        x = raw[i]
        y = (b0 * x + b2 * x2 - a1 * y1 - a2 * y2) / a0
        x2, x1, y2, y1 = x1, x, y1, y
        t = i / RATE
        tone = 0.3 * math.sin(math.tau * (220 + 600 * t) * t)
        out.append((y * 3 + tone) * env[i])
    write("boost.wav", out, 0.8)


def tone(name, freqs, dur, gain=0.7, attack=0.005, release=0.08, harmonics=3):
    n = int(dur * RATE)
    env = envelope(n, attack, release)
    out = []
    seg = n // len(freqs)
    for i in range(n):
        f = freqs[min(len(freqs) - 1, i // max(1, seg))]
        t = i / RATE
        s = sum(math.sin(math.tau * f * k * t) / k for k in range(1, harmonics + 1))
        out.append(s * env[i])
    write(name, out, gain)


def thump(name, freq, dur, noise_amt):
    n = int(dur * RATE)
    nz = lowpass(noise(n), 900)
    out = []
    for i in range(n):
        t = i / RATE
        e = math.exp(-t * 9)
        f = freq * (1 + 0.8 * math.exp(-t * 25))
        out.append(math.sin(math.tau * f * t) * e + nz[i] * noise_amt * math.exp(-t * 18))
    write(name, out, 0.85)


def fanfare():
    notes = [523.25, 659.25, 783.99, 1046.5]
    n = int(1.6 * RATE)
    out = [0.0] * n
    for k, f in enumerate(notes):
        start = int(k * 0.16 * RATE)
        length = n - start
        for i in range(length):
            t = i / RATE
            e = min(1.0, t / 0.01) * math.exp(-t * (2.5 if k == 3 else 5))
            out[start + i] += e * sum(math.sin(math.tau * f * h * t) / h for h in (1, 2, 3))
    write("finish.wav", out, 0.8)


def main():
    os.makedirs(OUT, exist_ok=True)
    engine_loop()
    tire_loop()
    wind_loop()
    boost()
    tone("count_beep.wav", [660.0], 0.22)
    tone("count_go.wav", [1320.0], 0.6, release=0.3)
    tone("checkpoint.wav", [880.0, 1320.0], 0.28, gain=0.5)
    tone("lap.wav", [659.25, 783.99, 1046.5], 0.5, gain=0.6)
    tone("drift_charge.wav", [1567.98], 0.12, gain=0.4, harmonics=1)
    thump("impact.wav", 70, 0.4, 0.9)
    thump("land.wav", 48, 0.35, 0.5)
    fanfare()


if __name__ == "__main__":
    main()
