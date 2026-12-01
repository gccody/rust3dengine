#!/usr/bin/env python3
"""Procedurally synthesizes every sound effect of Cinderfall Arena.

Pure standard library (no numpy) so it runs anywhere:

    python3 projects/arena/tools/gen_sounds.py

Writes 16-bit mono WAV files into projects/arena/assets/audio/. The output
is deterministic (fixed random seed), so re-running it produces identical
files.
"""

import math
import os
import random
import struct
import wave

RATE = 22050
OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "assets", "audio")
rng = random.Random(1337)


def silence(seconds):
    return [0.0] * int(seconds * RATE)


def noise(seconds):
    return [rng.uniform(-1.0, 1.0) for _ in range(int(seconds * RATE))]


def tone(seconds, f0, f1=None, shape="sine", phase=0.0):
    """Oscillator with an exponential pitch sweep from f0 to f1."""
    f1 = f0 if f1 is None else f1
    n = int(seconds * RATE)
    out = []
    for i in range(n):
        t = i / max(n - 1, 1)
        f = f0 * (f1 / f0) ** t
        phase += f / RATE
        p = phase % 1.0
        if shape == "sine":
            v = math.sin(2 * math.pi * p)
        elif shape == "saw":
            v = 2.0 * p - 1.0
        elif shape == "square":
            v = 1.0 if p < 0.5 else -1.0
        else:  # triangle
            v = 4.0 * abs(p - 0.5) - 1.0
        out.append(v)
    return out


def lowpass(x, cutoff0, cutoff1=None):
    """One-pole low-pass with a cutoff sweep (Hz)."""
    cutoff1 = cutoff0 if cutoff1 is None else cutoff1
    y, out, n = 0.0, [], len(x)
    for i, v in enumerate(x):
        t = i / max(n - 1, 1)
        c = cutoff0 * (cutoff1 / cutoff0) ** t
        a = 1.0 - math.exp(-2 * math.pi * c / RATE)
        y += a * (v - y)
        out.append(y)
    return out


def highpass(x, cutoff):
    lp = lowpass(x, cutoff)
    return [a - b for a, b in zip(x, lp)]


def env(x, attack=0.002, decay=0.2, curve=1.0):
    """Linear attack then exponential decay (decay = time constant in s)."""
    out = []
    for i, v in enumerate(x):
        t = i / RATE
        a = min(1.0, t / attack) if attack > 0 else 1.0
        d = math.exp(-((t / decay) ** curve)) if decay > 0 else 1.0
        out.append(v * a * d)
    return out


def mix(*tracks):
    n = max(len(t) for t, _ in tracks)
    out = [0.0] * n
    for t, g in tracks:
        for i, v in enumerate(t):
            out[i] += v * g
    return out


def concat(*parts):
    out = []
    for p in parts:
        out.extend(p)
    return out


def fade_tail(x, seconds=0.01):
    n = min(len(x), int(seconds * RATE))
    for i in range(n):
        x[len(x) - 1 - i] *= i / n
    return x


def normalize(x, peak=0.9):
    m = max((abs(v) for v in x), default=0.0)
    if m <= 0:
        return x
    return [v * peak / m for v in x]


def softclip(x, drive=1.5):
    return [math.tanh(v * drive) for v in x]


def write(name, samples, peak=0.9):
    samples = normalize(list(samples) if name == "ambient.wav" else fade_tail(list(samples)), peak)
    path = os.path.join(OUT, name)
    with wave.open(path, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        frames = b"".join(
            struct.pack("<h", max(-32767, min(32767, int(v * 32767)))) for v in samples
        )
        w.writeframes(frames)
    print(f"wrote {path} ({len(samples) / RATE:.2f} s)")


def main():
    os.makedirs(OUT, exist_ok=True)

    # Pulse rifle: tight noise crack + downward thump.
    crack = env(highpass(noise(0.14), 900), 0.001, 0.025)
    thump = env(tone(0.14, 220, 70), 0.001, 0.04)
    write("rifle.wav", softclip(mix((crack, 0.8), (thump, 0.9)), 2.0), 0.8)

    # Scattergun: big filtered blast with a long body.
    blast = env(lowpass(noise(0.45), 5000, 600), 0.001, 0.09)
    boom = env(tone(0.45, 140, 40), 0.001, 0.12)
    rattle = env(highpass(noise(0.45), 2500), 0.02, 0.05)
    write("shotgun.wav", softclip(mix((blast, 1.0), (boom, 1.0), (rattle, 0.3)), 2.5))

    # Cinder launcher: thunk + whoosh.
    thunk = env(tone(0.6, 160, 60, "triangle"), 0.001, 0.06)
    whoosh = env(lowpass(noise(0.6), 400, 3000), 0.05, 0.25)
    write("rocket_fire.wav", mix((thunk, 1.0), (whoosh, 0.7)))

    # Explosion: low rumble, crackle and a sub drop.
    body = env(lowpass(noise(1.6), 1800, 120), 0.002, 0.35)
    sub = env(tone(1.6, 90, 28), 0.002, 0.5)
    crackle = env([v if rng.random() < 0.04 else 0.0 for v in noise(1.6)], 0.01, 0.25)
    write("explosion.wav", softclip(mix((body, 1.0), (sub, 0.9), (crackle, 0.4)), 2.2), 0.95)

    # Hit marker tick and kill confirm.
    write("hit.wav", env(tone(0.06, 2400, 1800, "square"), 0.0005, 0.012), 0.45)
    write(
        "kill.wav",
        concat(
            env(tone(0.07, 1320, None, "triangle"), 0.001, 0.03),
            env(tone(0.18, 1980, None, "triangle"), 0.001, 0.06),
        ),
        0.55,
    )

    # Enemies.
    growl = [
        v * (0.6 + 0.4 * math.sin(i / RATE * 2 * math.pi * 31))
        for i, v in enumerate(tone(0.22, 190, 120, "saw"))
    ]
    write("enemy_hurt.wav", env(lowpass(growl, 1800), 0.003, 0.08), 0.6)
    death = mix(
        (env(lowpass(tone(0.7, 260, 45, "saw"), 1400, 300), 0.003, 0.25), 1.0),
        (env(lowpass(noise(0.7), 2500, 300), 0.003, 0.15), 0.6),
    )
    write("enemy_death.wav", softclip(death, 1.8), 0.8)
    write("drone_fire.wav", env(tone(0.28, 1500, 260, "square"), 0.001, 0.08), 0.5)
    write(
        "bolt_impact.wav",
        env(mix((highpass(noise(0.25), 1500), 0.6), (tone(0.25, 600, 200), 0.5)), 0.001, 0.05),
        0.5,
    )
    swing = env(lowpass(noise(0.3), 600, 2500), 0.04, 0.08)
    write("melee.wav", mix((swing, 1.0), (env(tone(0.3, 120, 80, "saw"), 0.01, 0.06), 0.5)), 0.6)
    write(
        "spawn.wav",
        mix(
            (env(tone(0.8, 200, 1600, "sine"), 0.2, 0.5, 2.0), 0.6),
            (env(lowpass(noise(0.8), 300, 4000), 0.3, 0.4, 2.0), 0.4),
        ),
        0.5,
    )

    # Player.
    write(
        "player_hurt.wav",
        mix(
            (env(tone(0.3, 110, 60), 0.001, 0.07), 1.0),
            (env(lowpass(noise(0.3), 900), 0.001, 0.05), 0.6),
        ),
        0.8,
    )
    write("jump.wav", env(lowpass(noise(0.18), 500, 1800), 0.01, 0.05), 0.3)
    write("land.wav", env(mix((tone(0.15, 90, 50), 1.0), (lowpass(noise(0.15), 400), 0.5)), 0.001, 0.03), 0.5)
    write("switch.wav", concat(env(highpass(noise(0.03), 2000), 0.0005, 0.006), silence(0.05),
                              env(highpass(noise(0.05), 1200), 0.0005, 0.01)), 0.5)
    write("empty.wav", env(highpass(noise(0.05), 3000), 0.0005, 0.004), 0.4)

    # Pickups and level.
    arp = concat(*[env(tone(0.09, f, None, "triangle"), 0.002, 0.05) for f in (523, 659, 784, 1046)])
    write("pickup_health.wav", arp, 0.6)
    chord = mix(
        (env(tone(0.6, 440, None, "square"), 0.002, 0.2), 0.3),
        (env(tone(0.6, 660, None, "square"), 0.002, 0.2), 0.3),
        (env(tone(0.6, 1320, None, "sine"), 0.002, 0.25), 0.5),
    )
    write("pickup_armor.wav", lowpass(chord, 3500), 0.6)
    write("pickup_ammo.wav", concat(env(highpass(noise(0.04), 1500), 0.0005, 0.01), silence(0.04),
                                   env(tone(0.08, 900, 1200, "square"), 0.001, 0.02)), 0.5)
    write("jump_pad.wav", mix((env(tone(0.5, 180, 900, "saw"), 0.005, 0.2), 0.5),
                             (env(lowpass(noise(0.5), 800, 5000), 0.01, 0.15), 0.5)), 0.6)
    write("lava.wav", env(lowpass(highpass(noise(0.4), 800), 4000), 0.01, 0.15), 0.5)

    # Game flow.
    horn = mix(
        (lowpass(tone(1.4, 98, None, "saw"), 900), 0.5),
        (lowpass(tone(1.4, 147, None, "saw"), 900), 0.4),
        (lowpass(tone(1.4, 196, None, "saw"), 1200), 0.3),
    )
    write("wave_start.wav", env(horn, 0.25, 0.9, 2.0), 0.7)
    rise = concat(*[env(tone(0.14, f, None, "triangle"), 0.003, 0.09) for f in (392, 523, 659, 784, 1046)])
    write("wave_clear.wav", rise, 0.6)
    fall = concat(*[env(tone(0.35, f, f * 0.94, "saw"), 0.005, 0.25) for f in (392, 330, 262, 196)])
    write("game_over.wav", lowpass(fall, 1500), 0.7)

    # Ambient loop: integer-cycle sines (seamless) plus a slow rumble.
    secs = 6.0
    n = int(secs * RATE)
    amb = []
    rumble = lowpass(noise(secs), 90)
    for i in range(n):
        t = i / RATE
        v = (
            0.35 * math.sin(2 * math.pi * 41.0 * t)
            + 0.25 * math.sin(2 * math.pi * 61.5 * t) * (0.6 + 0.4 * math.sin(2 * math.pi * t / secs))
            + 0.15 * math.sin(2 * math.pi * 82.0 * t + math.sin(2 * math.pi * t / 3.0))
        )
        amb.append(v + 3.0 * rumble[i])
    # Cross-fade the rumble tail into the head so the loop point is clean.
    xf = int(0.5 * RATE)
    for i in range(xf):
        a = i / xf
        amb[n - xf + i] = amb[n - xf + i] * (1 - a) + amb[i] * a
    write("ambient.wav", amb[xf:], 0.5)


if __name__ == "__main__":
    main()
