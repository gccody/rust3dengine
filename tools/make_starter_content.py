#!/usr/bin/env python3
"""Generates Ember's Starter Content library into ``content/starter/``.

The editor embeds these files and copies them into a project as
``assets/starter/<same relative path>`` so a beginner has sounds, music,
models, prototype textures and materials to build a first game with:

* ``sounds/``    12 casual-game sound effects (16-bit mono PCM WAV, 44.1 kHz)
* ``music/``     2 seamless music loops (16-bit mono PCM WAV, 22.05 kHz)
* ``models/``    9 low-poly props (glTF 2.0 binary, metres, +Y up)
* ``textures/``  5 tiling prototype grid textures (512x512 RGB PNG, 1 tile = 1 m) and
                 the tiling PBR textures of 10 surfaces (512x512 RGB PNG: base colour,
                 normal, occlusion-roughness-metallic, emission for lava)
* ``materials/`` 15 ``.material.ron`` assets (5 prototype grids; stone, wood, grass,
                 lava, gold, brick, concrete, tiles, metal and fabric on their PBR
                 textures), all projected in world space
* ``LICENSE.txt`` CC0 1.0 dedication

Everything is synthesised from code with the Python standard library only (no
numpy, no downloads), so the library has no third-party licence and the script
is the source of truth: change a recipe here and re-run it. Run from anywhere:

    python3 tools/make_starter_content.py

The output is deterministic (fixed random seeds, no timestamps): re-running it
produces byte-identical files. After writing, the script validates its own
output (WAV levels, DC and edges, loop seams, glb structure, index ranges, unit
normals, winding against normals, watertight outward-facing parts, PNG
tiling) and exits non-zero if anything is off.

All generated files are dedicated to the public domain under CC0 1.0.
"""

import json
import math
import os
import random
import struct
import sys
import wave
import zlib

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
OUT = os.path.join(ROOT, "content", "starter")
# Where the editor copies the library inside a project (paths inside files use it).
PROJECT_PREFIX = "assets/starter"

TAU = 2.0 * math.pi
SFX_RATE = 44100
MUSIC_RATE = 22050


def seeded(name):
    """A random generator seeded from a name, so each asset is independent of the others."""
    return random.Random(zlib.crc32(name.encode("utf-8")))


# ---------------------------------------------------------------------------
# Audio: oscillators, envelopes, filters, effects
# ---------------------------------------------------------------------------


def nsamp(seconds, sr):
    return int(round(seconds * sr))


def midi(note):
    """Frequency of a MIDI note number (A4 = 69 = 440 Hz)."""
    return 440.0 * 2.0 ** ((note - 69) / 12.0)


def _blep(t, dt):
    """PolyBLEP residual: removes the aliasing of a hard step at phase 0."""
    if t < dt:
        t /= dt
        return t + t - t * t - 1.0
    if t > 1.0 - dt:
        t = (t - 1.0) / dt
        return t * t + t + t + 1.0
    return 0.0


def osc(freqs, shape="sine", sr=SFX_RATE, duty=0.5, phase=None):
    """Band-limited oscillator over a per-sample frequency list (continuous phase)."""
    out = [0.0] * len(freqs)
    if phase is None:
        # Start every shape at a zero crossing so nothing clicks on.
        phase = 0.25 if shape == "tri" else 0.0
    p = phase
    if shape == "sine":
        for i, f in enumerate(freqs):
            out[i] = math.sin(TAU * p)
            p += f / sr
            p -= math.floor(p)
    elif shape == "tri":
        for i, f in enumerate(freqs):
            out[i] = 4.0 * abs(p - 0.5) - 1.0
            p += f / sr
            p -= math.floor(p)
    elif shape == "square":
        dc = 2.0 * duty - 1.0
        for i, f in enumerate(freqs):
            dt = f / sr
            v = 1.0 if p < duty else -1.0
            v += _blep(p, dt)
            q = p - duty
            if q < 0.0:
                q += 1.0
            v -= _blep(q, dt)
            out[i] = v - dc
            p += dt
            p -= math.floor(p)
    elif shape == "saw":
        for i, f in enumerate(freqs):
            dt = f / sr
            out[i] = 2.0 * p - 1.0 - _blep(p, dt)
            p += dt
            p -= math.floor(p)
    else:
        raise ValueError(shape)
    return out


def const(value, n):
    return [value] * n


def sweep(n, f0, f1, power=1.0):
    """Exponential frequency glide from f0 to f1; power > 1 eases out (fast start)."""
    out = [0.0] * n
    ratio = f1 / f0
    for i in range(n):
        t = i / max(n - 1, 1)
        t = 1.0 - (1.0 - t) ** power
        out[i] = f0 * ratio**t
    return out


def vibrato(freqs, sr, rate, depth, delay=0.0, rise=0.05):
    """Applies a sine vibrato (depth = fraction of the frequency) after `delay` seconds."""
    out = list(freqs)
    for i in range(len(out)):
        t = i / sr
        if t < delay:
            continue
        ramp = min(1.0, (t - delay) / rise) if rise > 0 else 1.0
        out[i] *= 1.0 + depth * ramp * math.sin(TAU * rate * (t - delay))
    return out


def noise(n, rng):
    return [rng.uniform(-1.0, 1.0) for _ in range(n)]


def env_ad(n, sr, attack, tau, hold=0.0):
    """Short linear attack, optional hold, then exponential decay with time constant tau."""
    out = [0.0] * n
    for i in range(n):
        t = i / sr
        if t < attack:
            out[i] = t / attack
        elif t < attack + hold:
            out[i] = 1.0
        else:
            out[i] = math.exp(-(t - attack - hold) / tau)
    return out


def env_adsr(n, sr, a, d, s, r, gate):
    """ADSR; the release starts at `gate` seconds (from the level reached there)."""
    out = [0.0] * n
    level = 0.0
    for i in range(n):
        t = i / sr
        if t < gate:
            if t < a:
                level = t / a
            elif t < a + d:
                level = 1.0 - (1.0 - s) * ((t - a) / d)
            else:
                level = s
            out[i] = level
        else:
            out[i] = level * max(0.0, 1.0 - (t - gate) / r)
    return out


def mul(a, b):
    return [x * y for x, y in zip(a, b)]


def scale(a, g):
    return [x * g for x in a]


def mix(n, *parts):
    """Mixes (samples, gain[, offset_samples]) tuples into a buffer of n samples."""
    out = [0.0] * n
    for part in parts:
        samples, gain = part[0], part[1]
        off = part[2] if len(part) > 2 else 0
        for i, v in enumerate(samples):
            j = i + off
            if 0 <= j < n:
                out[j] += v * gain
    return out


def _biquad_coefs(kind, f, q, sr):
    f = min(max(f, 10.0), sr * 0.45)
    w = TAU * f / sr
    cw, sw = math.cos(w), math.sin(w)
    alpha = sw / (2.0 * q)
    if kind == "lp":
        b0, b1, b2 = (1 - cw) / 2, 1 - cw, (1 - cw) / 2
    elif kind == "hp":
        b0, b1, b2 = (1 + cw) / 2, -(1 + cw), (1 + cw) / 2
    elif kind == "bp":
        b0, b1, b2 = alpha, 0.0, -alpha
    else:
        raise ValueError(kind)
    a0, a1, a2 = 1 + alpha, -2 * cw, 1 - alpha
    return b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0


def biquad(x, kind, freq, q=0.7071, sr=SFX_RATE):
    """RBJ biquad (lp/hp/bp); `freq` may be a per-sample list (coefficients update every 16)."""
    varying = isinstance(freq, list)
    b0, b1, b2, a1, a2 = _biquad_coefs(kind, freq[0] if varying else freq, q, sr)
    x1 = x2 = y1 = y2 = 0.0
    out = [0.0] * len(x)
    for i, v in enumerate(x):
        if varying and i % 16 == 0:
            b0, b1, b2, a1, a2 = _biquad_coefs(kind, freq[i], q, sr)
        y = b0 * v + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2
        x2, x1, y2, y1 = x1, v, y1, y
        out[i] = y
    return out


def onepole_lp(x, cutoff, sr):
    a = 1.0 - math.exp(-TAU * cutoff / sr)
    y, out = 0.0, [0.0] * len(x)
    for i, v in enumerate(x):
        y += a * (v - y)
        out[i] = y
    return out


def softclip(x, drive):
    k = math.tanh(drive)
    return [math.tanh(v * drive) / k for v in x]


def reverb(x, sr, size=0.7, damp=0.35, wet=0.2):
    """Small Schroeder/Freeverb-style reverb (4 damped combs + 2 allpasses), mono."""
    s = sr / 44100.0
    combs = [int(d * s) for d in (1116, 1277, 1422, 1557)]
    aps = [int(d * s) for d in (556, 341)]
    fb = 0.70 + 0.27 * size
    n = len(x)
    acc = [0.0] * n
    for d in combs:
        buf = [0.0] * d
        idx, store = 0, 0.0
        for i in range(n):
            out = buf[idx]
            store = out * (1.0 - damp) + store * damp
            buf[idx] = x[i] * 0.015 + store * fb
            idx += 1
            if idx == d:
                idx = 0
            acc[i] += out
    for d in aps:
        buf = [0.0] * d
        idx = 0
        for i in range(n):
            b = buf[idx]
            v = acc[i]
            buf[idx] = v + b * 0.5
            acc[i] = b - v
            idx += 1
            if idx == d:
                idx = 0
    return [a + r * wet * 3.0 for a, r in zip(x, acc)]


def echo(x, sr, seconds, feedback, wet, tone=3000.0):
    """Feedback delay with a darkening low-pass in the loop."""
    d = max(1, nsamp(seconds, sr))
    buf = [0.0] * d
    a = 1.0 - math.exp(-TAU * tone / sr)
    lp, idx, out = 0.0, 0, [0.0] * len(x)
    for i, v in enumerate(x):
        delayed = buf[idx]
        lp += a * (delayed - lp)
        buf[idx] = v + lp * feedback
        idx = (idx + 1) % d
        out[i] = v + lp * wet
    return out


def dc_block(x, sr, cutoff=12.0):
    r = math.exp(-TAU * cutoff / sr)
    prev_x = prev_y = 0.0
    out = [0.0] * len(x)
    for i, v in enumerate(x):
        y = v - prev_x + r * prev_y
        prev_x, prev_y = v, y
        out[i] = y
    return out


def db(level_db):
    return 10.0 ** (level_db / 20.0)


def finish_sfx(x, sr, peak_db=-3.0, fade_in=0.001, fade_out=0.012):
    """DC-blocks, fades both ends with raised-cosine ramps and normalises the peak."""
    y = dc_block(x, sr)
    n = len(y)
    fi, fo = max(1, nsamp(fade_in, sr)), max(1, nsamp(fade_out, sr))
    for i in range(min(fi, n)):
        y[i] *= 0.5 - 0.5 * math.cos(math.pi * i / fi)
    for i in range(min(fo, n)):
        y[n - 1 - i] *= 0.5 - 0.5 * math.cos(math.pi * i / fo)
    peak = max(abs(v) for v in y)
    g = db(peak_db) / peak
    return [v * g for v in y]


def to_pcm16(x):
    return b"".join(struct.pack("<h", max(-32767, min(32767, int(round(v * 32767))))) for v in x)


def write_wav(path, samples, sr):
    with wave.open(path, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(sr)
        w.writeframes(to_pcm16(samples))


# ---------------------------------------------------------------------------
# Sound effects (44.1 kHz)
# ---------------------------------------------------------------------------

SR = SFX_RATE


def tone_note(freq, seconds, shape, duty=0.5, vib=None):
    n = nsamp(seconds, SR)
    f = const(freq, n)
    if vib:
        f = vibrato(f, SR, *vib)
    return osc(f, shape, SR, duty)


def sfx_coin():
    # Classic two-note chime: a short B5 straight into a ringing E6.
    n = nsamp(0.4, SR)
    t1 = 0.07
    a = mix(
        nsamp(t1 + 0.004, SR),
        (tone_note(midi(83), t1 + 0.004, "square"), 0.55),
        (tone_note(midi(83), t1 + 0.004, "tri"), 0.5),
    )
    a = mul(a, env_adsr(len(a), SR, 0.001, 0.03, 0.8, 0.004, t1))
    m = 0.4 - t1
    b = mix(
        nsamp(m, SR),
        (tone_note(midi(88), m, "square"), 0.5),
        (tone_note(midi(88), m, "tri"), 0.55),
        (tone_note(midi(100), m, "sine"), 0.12),
    )
    b = mul(b, env_ad(len(b), SR, 0.001, 0.09, hold=0.03))
    x = mix(n, (a, 1.0), (b, 1.0, nsamp(t1, SR)))
    x = biquad(x, "lp", 7500.0, 0.6)
    x = reverb(x, SR, size=0.4, damp=0.5, wet=0.06)
    return finish_sfx(x, SR, fade_out=0.02)


def sfx_pickup():
    # Soft rising "bloop" arpeggio: each note slides up into pitch.
    n = nsamp(0.3, SR)
    parts = []
    for k, (note, start) in enumerate(((79, 0.0), (84, 0.055), (88, 0.11))):
        length = 0.3 - start
        m = nsamp(length, SR)
        f = [midi(note) * (0.82 + 0.18 * min(1.0, i / (0.025 * SR))) for i in range(m)]
        v = mix(m, (osc(f, "sine", SR), 0.8), (osc(f, "tri", SR), 0.3))
        tau = 0.045 if k < 2 else 0.07
        parts.append((mul(v, env_ad(m, SR, 0.003, tau)), 1.0, nsamp(start, SR)))
    x = mix(n, *parts)
    x = biquad(x, "lp", 5000.0)
    x = reverb(x, SR, size=0.35, damp=0.5, wet=0.07)
    return finish_sfx(x, SR, fade_out=0.02)


def sfx_jump():
    # Upward square/triangle sweep with a light vibrato.
    n = nsamp(0.25, SR)
    f = sweep(n, 250.0, 760.0, power=1.8)
    f = vibrato(f, SR, 22.0, 0.025, delay=0.02, rise=0.05)
    x = mix(n, (osc(f, "square", SR, 0.5), 0.45), (osc(f, "tri", SR), 0.7))
    e = [min(1.0, i / (0.003 * SR)) * (1.0 - i / n) ** 1.6 for i in range(n)]
    x = biquad(mul(x, e), "lp", 4200.0)
    return finish_sfx(x, SR)


def sfx_hurt():
    # Downward crunchy sweep: two detuned pulses, ring-mod wobble and gritty noise.
    rng = seeded("hurt")
    n = nsamp(0.3, SR)
    f = sweep(n, 620.0, 120.0, power=1.4)
    f2 = [v * 1.03 for v in f]
    tone = mix(n, (osc(f, "square", SR, 0.5), 0.5), (osc(f2, "square", SR, 0.3), 0.4))
    tone = [v * (0.65 + 0.35 * math.sin(TAU * 38.0 * i / SR)) for i, v in enumerate(tone)]
    # Sample-and-hold noise at ~3 kHz: a lo-fi crunch.
    crunch, held = [0.0] * n, 0.0
    for i in range(n):
        if i % 14 == 0:
            held = rng.uniform(-1.0, 1.0)
        crunch[i] = held
    crunch = biquad(crunch, "lp", 3500.0)
    x = mix(n, (tone, 1.0), (mul(crunch, env_ad(n, SR, 0.001, 0.06)), 0.55))
    e = [min(1.0, i / (0.001 * SR)) * (1.0 - i / n) ** 1.3 for i in range(n)]
    x = softclip(biquad(mul(x, e), "lp", 5000.0), 1.6)
    return finish_sfx(x, SR)


def sfx_win():
    # Fanfare: C-E-G-C' staccato pickup, then a held C major chord with vibrato on top.
    n = nsamp(1.35, SR)
    parts = []
    step = 0.095
    for k, note in enumerate((72, 76, 79)):
        m = nsamp(step + 0.03, SR)
        v = mix(m, (tone_note(midi(note), step + 0.03, "square", 0.5), 0.4),
                (tone_note(midi(note), step + 0.03, "tri"), 0.5))
        parts.append((mul(v, env_adsr(m, SR, 0.002, 0.05, 0.7, 0.02, step - 0.01)), 1.9,
                      nsamp(k * step, SR)))
    start = 3 * step
    m = n - nsamp(start, SR)
    hold = 1.35 - start
    vib = (5.5, 0.006, 0.18, 0.15)
    chord = mix(
        m,
        (tone_note(midi(84), hold, "square", 0.5, vib), 0.42),
        (tone_note(midi(84), hold, "tri", vib=vib), 0.35),
        (tone_note(midi(79), hold, "tri"), 0.42),
        (tone_note(midi(76), hold, "tri"), 0.42),
        (tone_note(midi(72), hold, "square", 0.25), 0.16),
        (tone_note(midi(48), hold, "tri"), 0.45),
    )
    e = [min(1.0, i / (0.004 * SR)) * (0.6 + 0.4 * math.exp(-i / (0.12 * SR)))
         * math.exp(-i / (0.9 * SR)) for i in range(m)]
    parts.append((mul(chord, e), 1.0, nsamp(start, SR)))
    x = mix(n, *parts)
    x = biquad(x, "lp", 6000.0)
    x = reverb(x, SR, size=0.55, damp=0.45, wet=0.12)
    return finish_sfx(x, SR, fade_out=0.08)


def sfx_lose():
    # "Wah wah wah waaah": chromatic descent through a sweeping resonant filter.
    n = nsamp(1.35, SR)
    notes = ((67, 0.0, 0.27), (66, 0.29, 0.27), (65, 0.58, 0.27), (64, 0.87, 0.48))
    parts = []
    for k, (note, start, length) in enumerate(notes):
        last = k == len(notes) - 1
        m = nsamp(length + 0.03, SR)
        f = const(midi(note), m)
        if last:
            f = vibrato(f, SR, 5.0, 0.012, delay=0.06, rise=0.1)
            f = [v * (1.0 - 0.03 * max(0.0, i / m - 0.6) / 0.4) for i, v in enumerate(f)]
        v = mix(m, (osc(f, "saw", SR), 0.7), (osc([x * 0.5 for x in f], "square", SR, 0.5), 0.25))
        cut = []
        for i in range(m):
            t = i / SR
            if last:
                wah = 0.5 + 0.5 * math.sin(TAU * 5.0 * t - math.pi / 2)
                cut.append(450.0 + 1400.0 * wah * min(1.0, t / 0.08))
            else:
                cut.append(350.0 + 1500.0 * math.sin(math.pi * min(1.0, t / length)) ** 0.8)
        v = biquad(v, "lp", cut, 3.0)
        e = env_adsr(m, SR, 0.02, 0.05, 0.85, 0.03, length)
        if last:
            e = [a * math.exp(-i / (0.9 * SR)) for i, a in enumerate(e)]
        parts.append((mul(v, e), 1.0, nsamp(start, SR)))
    x = mix(n, *parts)
    x = reverb(x, SR, size=0.45, damp=0.5, wet=0.08)
    return finish_sfx(x, SR, fade_out=0.06)


def sfx_click():
    # Short UI tick: a damped 2.4 kHz ping with a tiny noise transient.
    rng = seeded("click")
    n = nsamp(0.05, SR)
    ping = mul(osc(const(2400.0, n), "sine", SR), env_ad(n, SR, 0.0003, 0.006))
    body = mul(osc(const(900.0, n), "sine", SR), env_ad(n, SR, 0.0003, 0.004))
    tick = mul(biquad(noise(n, rng), "hp", 3000.0), env_ad(n, SR, 0.0002, 0.0012))
    x = mix(n, (ping, 0.8), (body, 0.4), (tick, 0.5))
    return finish_sfx(x, SR, fade_in=0.0003, fade_out=0.004)


def sfx_explosion():
    rng = seeded("explosion")
    n = nsamp(1.2, SR)
    cut = sweep(n, 4200.0, 160.0, power=1.6)
    body = biquad(noise(n, rng), "lp", cut, 0.9)
    body = mul(body, [min(1.0, i / (0.002 * SR)) * math.exp(-((i / SR) / 0.3) ** 0.9)
                      for i in range(n)])
    brown, acc = [0.0] * n, 0.0
    for i in range(n):
        acc = acc * 0.995 + rng.uniform(-1.0, 1.0) * 0.1
        brown[i] = acc
    rumble = mul(biquad(brown, "lp", 180.0), env_ad(n, SR, 0.01, 0.45))
    thump = mul(osc(sweep(n, 120.0, 36.0, power=2.0), "sine", SR), env_ad(n, SR, 0.002, 0.2))
    crack = [rng.uniform(-1.0, 1.0) if rng.random() < 0.012 else 0.0 for _ in range(n)]
    crack = mul(biquad(crack, "hp", 1500.0), env_ad(n, SR, 0.02, 0.22))
    x = mix(n, (body, 1.0), (rumble, 1.6), (thump, 0.9), (crack, 1.2))
    x = softclip(x, 1.8)
    x = reverb(x, SR, size=0.65, damp=0.6, wet=0.15)
    return finish_sfx(x, SR, fade_out=0.15)


def sfx_footstep():
    rng = seeded("footstep")
    n = nsamp(0.12, SR)
    thud = mul(biquad(noise(n, rng), "lp", 900.0, 0.8), env_ad(n, SR, 0.002, 0.024))
    low = mul(osc(sweep(n, 100.0, 55.0), "sine", SR), env_ad(n, SR, 0.002, 0.03))
    scuff = mul(biquad(noise(n, rng), "bp", 2600.0, 1.2), env_ad(n, SR, 0.004, 0.012))
    x = mix(n, (thud, 1.6), (low, 0.45), (scuff, 0.4, nsamp(0.006, SR)))
    return finish_sfx(x, SR, fade_out=0.015)


def sfx_checkpoint():
    # Bright bell "ding" (A5) answered by a shimmering E6.
    n = nsamp(0.8, SR)

    def bell(freq, m, tau, shimmer):
        partials = [
            (1.0, 1.0, tau),
            (2.0, 0.35, tau * 0.45),
            (3.0, 0.12, tau * 0.3),
            (4.2, 0.08, 0.03),
        ]
        parts = [(mul(tone_note(freq * r, m / SR, "sine"), env_ad(m, SR, 0.0015, t)), g)
                 for r, g, t in partials]
        if shimmer:
            parts.append((mul(tone_note(freq * 1.0045, m / SR, "sine"),
                              env_ad(m, SR, 0.0015, tau)), 0.8))
        return mix(m, *parts)

    first = bell(midi(81), n, 0.3, False)
    off = nsamp(0.11, SR)
    second = bell(midi(88), n - off, 0.32, True)
    x = mix(n, (first, 0.7), (second, 0.8, off))
    x = reverb(x, SR, size=0.6, damp=0.4, wet=0.18)
    return finish_sfx(x, SR, fade_out=0.06)


def sfx_powerup():
    # Three rising four-note arpeggios, each a whole tone higher, then a ringing top note.
    n = nsamp(0.6, SR)
    seq = []
    for base in (72, 74, 76):
        seq += [base, base + 4, base + 7, base + 12]
    step = nsamp(0.038, SR)
    f = []
    for note in seq:
        f += const(midi(note), step)
    f += const(midi(seq[-1]), n - len(f))
    f = onepole_lp(f, 250.0, SR)  # 0.6 ms glide between steps: no clicks, a hint of sweep
    f = vibrato(f, SR, 9.0, 0.012, delay=0.46, rise=0.05)
    x = mix(n, (osc(f, "square", SR, 0.25), 0.45), (osc([v * 0.5 for v in f], "tri", SR), 0.6))
    tail = len(seq) * step
    e = [min(1.0, i / (0.003 * SR)) * (1.0 if i < tail else math.exp(-(i - tail) / (0.05 * SR)))
         for i in range(n)]
    x = biquad(mul(x, e), "lp", 6000.0)
    x = reverb(x, SR, size=0.4, damp=0.5, wet=0.08)
    return finish_sfx(x, SR, fade_out=0.02)


def sfx_door():
    # Wooden creak (stick-slip impulses through wood formants), a slide, then a thunk.
    rng = seeded("door")
    n = nsamp(0.8, SR)
    creak_len = nsamp(0.52, SR)
    pulses = [0.0] * n
    t, i = 0.0, 0
    while i < creak_len:
        u = i / creak_len
        rate = 38.0 + 55.0 * u + 18.0 * math.sin(TAU * 2.3 * u)
        pulses[i] = 1.0 * (0.7 + 0.3 * rng.random())
        i += max(1, int(SR / rate * (0.85 + 0.3 * rng.random())))
    swell = [math.sin(math.pi * min(1.0, j / creak_len)) ** 0.6 if j < creak_len else 0.0
             for j in range(n)]
    pulses = mul(pulses, swell)
    creak = mix(
        n,
        (biquad(pulses, "bp", 420.0, 9.0), 1.0),
        (biquad(pulses, "bp", 870.0, 7.0), 0.7),
        (biquad(pulses, "bp", 1700.0, 6.0), 0.35),
    )
    brown, acc = [0.0] * n, 0.0
    for j in range(n):
        acc = acc * 0.99 + rng.uniform(-1.0, 1.0) * 0.1
        brown[j] = acc
    slide = mul(biquad(brown, "lp", 350.0), swell)
    hit = nsamp(0.56, SR)
    m = n - hit
    thunk = mix(
        m,
        (mul(osc(sweep(m, 125.0, 55.0, 2.0), "sine", SR), env_ad(m, SR, 0.001, 0.07)), 1.0),
        (mul(biquad(noise(m, rng), "lp", 600.0), env_ad(m, SR, 0.001, 0.025)), 0.9),
        (mul(biquad(noise(m, rng), "bp", 230.0, 5.0), env_ad(m, SR, 0.001, 0.05)), 1.4),
    )
    x = mix(n, (creak, 3.2), (slide, 0.7), (thunk, 1.0, hit))
    x = softclip(x, 1.3)
    x = reverb(x, SR, size=0.45, damp=0.55, wet=0.12)
    return finish_sfx(x, SR, fade_out=0.05)


SOUNDS = {
    "coin.wav": sfx_coin,
    "pickup.wav": sfx_pickup,
    "jump.wav": sfx_jump,
    "hurt.wav": sfx_hurt,
    "win.wav": sfx_win,
    "lose.wav": sfx_lose,
    "click.wav": sfx_click,
    "explosion.wav": sfx_explosion,
    "footstep.wav": sfx_footstep,
    "checkpoint.wav": sfx_checkpoint,
    "powerup.wav": sfx_powerup,
    "door.wav": sfx_door,
}

# ---------------------------------------------------------------------------
# Music loops (22.05 kHz), rendered into circular buffers so they loop seamlessly
# ---------------------------------------------------------------------------

MR = MUSIC_RATE


class LoopBus:
    """A circular buffer: notes that run past the end wrap into the start."""

    def __init__(self, n):
        self.n = n
        self.buf = [0.0] * n

    def add(self, samples, start, gain=1.0):
        n, buf = self.n, self.buf
        for i, v in enumerate(samples):
            buf[(start + i) % n] += v * gain


def circular(fx, x):
    """Runs a stateful effect over two loop cycles and keeps the second (steady state)."""
    n = len(x)
    return fx(x + x)[n:]


def m_lead(freq, seconds):
    rel = 0.07
    n = nsamp(seconds + rel, MR)
    f = vibrato(const(freq, n), MR, 5.5, 0.006, delay=0.14, rise=0.1)
    x = mix(n, (osc(f, "square", MR, 0.25), 0.6), (osc(f, "tri", MR), 0.5))
    x = mul(x, env_adsr(n, MR, 0.004, 0.09, 0.6, rel, seconds))
    return biquad(x, "lp", 4200.0, sr=MR)


def m_arp(freq, seconds):
    n = nsamp(seconds + 0.05, MR)
    return mul(osc(const(freq, n), "tri", MR), env_ad(n, MR, 0.002, 0.05))


def m_bass(freq, seconds):
    rel = 0.03
    n = nsamp(seconds + rel, MR)
    x = mix(n, (osc(const(freq, n), "tri", MR), 0.8), (osc(const(freq, n), "square", MR, 0.5), 0.3))
    x = mul(x, env_adsr(n, MR, 0.003, 0.12, 0.65, rel, seconds - 0.01))
    return biquad(x, "lp", 1100.0, sr=MR)


def m_kick(rng):
    n = nsamp(0.28, MR)
    body = mul(osc(sweep(n, 170.0, 46.0, power=2.5), "sine", MR), env_ad(n, MR, 0.001, 0.1))
    click = mul(biquad(noise(n, rng), "lp", 2500.0, sr=MR), env_ad(n, MR, 0.0005, 0.003))
    return mix(n, (body, 1.0), (click, 0.4))


def m_snare(rng):
    n = nsamp(0.2, MR)
    rattle = mul(biquad(noise(n, rng), "bp", 2200.0, 0.6, sr=MR), env_ad(n, MR, 0.001, 0.06))
    body = mul(osc(sweep(n, 200.0, 160.0), "sine", MR), env_ad(n, MR, 0.001, 0.035))
    return mix(n, (rattle, 1.0), (body, 0.6))


def m_hat(rng, open_hat=False):
    n = nsamp(0.22 if open_hat else 0.06, MR)
    tau = 0.07 if open_hat else 0.016
    return mul(biquad(noise(n, rng), "hp", 7000.0, sr=MR), env_ad(n, MR, 0.0005, tau))


def music_adventure():
    """Upbeat C major chiptune, 128 BPM, 8 bars of I-V-vi-IV (15 s)."""
    rng = seeded("adventure")
    bpm = 128.0
    beat = 60.0 / bpm
    bars = 8
    n = nsamp(bars * 4 * beat, MR)
    at = lambda b: nsamp(b * beat, MR)  # noqa: E731 - beat position to sample index
    lead, arp, bass, drums = LoopBus(n), LoopBus(n), LoopBus(n), LoopBus(n)

    C, G, Am, F = (48, 52, 55), (43, 47, 50), (45, 48, 52), (41, 45, 48)
    progression = [C, G, Am, F, C, G, Am, F]

    # Melody: (beat in bar, length in beats, MIDI note); strong beats on chord tones.
    melody = [
        [(0, 1, 76), (1, 0.5, 79), (1.5, 1, 84), (2.5, 0.5, 79), (3, 0.5, 76), (3.5, 0.5, 79)],
        [(0, 1, 74), (1, 0.5, 79), (1.5, 1, 83), (2.5, 0.5, 81), (3, 1, 79)],
        [(0, 1, 84), (1, 0.5, 83), (1.5, 1, 81), (2.5, 0.5, 76), (3, 0.5, 81), (3.5, 0.5, 83)],
        [(0, 1.5, 84), (1.5, 0.5, 81), (2, 1, 77), (3, 1, 79)],
        [(0, 0.5, 76), (0.5, 0.5, 79), (1, 0.5, 84), (1.5, 1, 88), (2.5, 0.5, 86), (3, 1, 84)],
        [(0, 1, 83), (1, 0.5, 86), (1.5, 0.5, 83), (2, 1, 79), (3, 0.5, 81), (3.5, 0.5, 83)],
        [(0, 1, 84), (1, 1, 88), (2, 0.5, 86), (2.5, 0.5, 84), (3, 1, 83)],
        [(0, 1, 81), (1, 0.5, 77), (1.5, 0.5, 81), (2, 1, 79), (3, 0.5, 79), (3.5, 0.5, 74)],
    ]
    for bar, notes in enumerate(melody):
        for b, length, note in notes:
            lead.add(m_lead(midi(note), length * beat * 0.92), at(bar * 4 + b))

    for bar, chord in enumerate(progression):
        root = chord[0]
        # Bass: driving eighths, root / octave / fifth.
        pattern = [0, 0, 12, 0, 7, 0, 12, 7]
        if bar == bars - 1:
            pattern = [0, 0, 12, 0, 7, 9, 11, 12]  # walk-up into the loop start
        for k, iv in enumerate(pattern):
            bass.add(m_bass(midi(root - 12 + iv + 12), beat * 0.5), at(bar * 4 + k * 0.5))
        # Arpeggio: sixteenths over the chord an octave up.
        tones = [chord[0] + 12, chord[1] + 12, chord[2] + 12, chord[0] + 24]
        for k in range(16):
            arp.add(m_arp(midi(tones[(k * 3) % 4] if k % 4 == 3 else tones[k % 4]), beat * 0.25),
                    at(bar * 4 + k * 0.25))
        # Drums (16 steps per bar).
        kicks = [0, 8, 10] if bar % 2 else [0, 7, 8]
        snares = [4, 12] if bar != bars - 1 else [4, 12, 13, 14, 15]
        for s in kicks:
            drums.add(m_kick(rng), at(bar * 4 + s * 0.25), 0.7)
        for s in snares:
            drums.add(m_snare(rng), at(bar * 4 + s * 0.25), 0.55 if s in (4, 12) else 0.35)
        for s in range(0, 16, 2):
            if s == 14 and bar % 2 == 1:
                drums.add(m_hat(rng, True), at(bar * 4 + s * 0.25), 0.22)
            else:
                drums.add(m_hat(rng), at(bar * 4 + s * 0.25), 0.28 if s % 4 == 2 else 0.17)

    lead_fx = circular(lambda x: echo(x, MR, beat * 0.75, 0.25, 0.22, 2500.0), lead.buf)
    x = [a * 0.34 + b * 0.11 + c * 0.36 + d * 0.62
         for a, b, c, d in zip(lead_fx, arp.buf, bass.buf, drums.buf)]
    x = circular(lambda y: reverb(y, MR, size=0.5, damp=0.5, wet=0.08), x)
    return finish_loop(x)


def m_pad(freqs, seconds):
    rel = 1.6
    n = nsamp(seconds + rel, MR)
    voices = []
    for k, f in enumerate(freqs):
        for detune in (-0.0045, 0.0045):
            voices.append((osc(const(f * (1.0 + detune), n), "saw", MR, phase=(k * 0.37) % 1.0),
                           1.0))
    x = mix(n, *voices)
    x = biquad(x, "lp", 900.0, 0.6, sr=MR)
    x = onepole_lp(x, 2200.0, MR)
    a = 0.9
    e = [0.0] * n
    for i in range(n):
        t = i / MR
        if t < a:
            e[i] = math.sin(0.5 * math.pi * t / a) ** 2
        elif t < seconds:
            e[i] = 1.0
        else:
            e[i] = math.cos(0.5 * math.pi * min(1.0, (t - seconds) / rel)) ** 2
    return mul(x, e)


def m_pluck(freq, seconds):
    """Soft FM "kalimba": the modulation index decays faster than the tone."""
    n = nsamp(seconds, MR)
    out = [0.0] * n
    pc = pm = 0.0
    dc, dm = freq / MR, freq * 2.0 / MR
    for i in range(n):
        t = i / MR
        index = 1.6 * math.exp(-t / 0.08)
        out[i] = math.sin(TAU * pc + index * math.sin(TAU * pm))
        pc += dc
        pm += dm
        pc -= math.floor(pc)
        pm -= math.floor(pm)
    e = [min(1.0, i / (0.003 * MR)) * math.exp(-(i / MR) / 0.55) for i in range(n)]
    tail = nsamp(0.05, MR)
    for i in range(tail):
        e[n - 1 - i] *= i / tail
    return mul(out, e)


def m_sub(freq, seconds):
    n = nsamp(seconds + 0.6, MR)
    x = mix(n, (osc(const(freq, n), "sine", MR), 1.0), (osc(const(2 * freq, n), "sine", MR), 0.3))
    e = [0.0] * n
    for i in range(n):
        t = i / MR
        if t < 0.25:
            e[i] = t / 0.25
        elif t < seconds:
            e[i] = 1.0
        else:
            e[i] = max(0.0, 1.0 - (t - seconds) / 0.6)
    return mul(x, e)


def music_calm():
    """Gentle F major ambient loop: pad, soft plucks with echo, sub bass; 80 BPM, 4 bars (12 s)."""
    bpm = 80.0
    beat = 60.0 / bpm
    bars = 4
    n = nsamp(bars * 4 * beat, MR)
    at = lambda b: nsamp(b * beat, MR)  # noqa: E731 - beat position to sample index
    pad, pluck, sub = LoopBus(n), LoopBus(n), LoopBus(n)

    # Fmaj7, Dm7, Bbmaj7, Csus4 -> C (voiced around middle C).
    chords = [
        ([53, 57, 60, 64], 41),
        ([53, 57, 60, 62], 38),
        ([53, 57, 58, 62], 34),
        ([53, 55, 60, 65], 36),
    ]
    for bar, (voicing, root) in enumerate(chords):
        pad.add(m_pad([midi(v) for v in voicing], 4 * beat), at(bar * 4))
        sub.add(m_sub(midi(root + 12), 4 * beat - 0.2), at(bar * 4))
    melody = [
        [(0, 69), (1.5, 72), (2, 76), (3.5, 74)],
        [(0, 74), (1, 77), (2, 81), (3.5, 79)],
        [(0, 77), (1.5, 74), (2, 70), (3, 74)],
        [(0, 72), (1, 77), (2, 76), (3, 67)],
    ]
    for bar, notes in enumerate(melody):
        for b, note in notes:
            pluck.add(m_pluck(midi(note), 2.4), at(bar * 4 + b))
    # Quiet high answer notes on the last eighth of bars 2 and 4.
    for bar, note in ((1, 84), (3, 79)):
        pluck.add(m_pluck(midi(note), 2.0), at(bar * 4 + 3.0), 0.4)

    pluck_fx = circular(lambda x: echo(x, MR, beat * 0.75, 0.38, 0.35, 2200.0), pluck.buf)
    x = [a * 0.055 + b * 0.32 + c * 0.12 for a, b, c in zip(pad.buf, pluck_fx, sub.buf)]
    x = circular(lambda y: reverb(y, MR, size=0.85, damp=0.45, wet=0.3), x)
    return finish_loop(x)


def finish_loop(x):
    """Circular DC removal, gentle saturation and a -6 dBFS peak; no fades (the loop is
    continuous, and every step is memoryless or run circularly)."""
    y = circular(lambda v: dc_block(v, MR), x)
    g = 1.0 / max(abs(v) for v in y)
    y = softclip([v * g for v in y], 1.4)
    mean = sum(y) / len(y)
    y = [v - mean for v in y]
    g = db(-6.0) / max(abs(v) for v in y)
    return [v * g for v in y]


MUSIC = {
    "adventure_loop.wav": music_adventure,
    "calm_loop.wav": music_calm,
}

# ---------------------------------------------------------------------------
# Textures: prototype grids
# ---------------------------------------------------------------------------

TEX_SIZE = 512
# (base, major line, minor line) in sRGB 0-255.
GRIDS = {
    "grid_dark.png": ((52, 54, 59), (104, 108, 116), (70, 73, 79)),
    "grid_light.png": ((206, 208, 211), (142, 145, 150), (184, 186, 190)),
    "grid_orange.png": ((236, 128, 44), (178, 82, 20), (216, 108, 34)),
    "grid_green.png": ((92, 172, 74), (50, 116, 42), (76, 150, 62)),
    "grid_blue.png": ((64, 134, 212), (32, 84, 160), (52, 114, 190)),
}


def line_coverage(size, spacing, width):
    """Anti-aliased coverage of lines of `width` px centred on multiples of `spacing`.

    Lines on the texture border are split across both edges, so the texture tiles."""
    out = []
    for i in range(size):
        c = i + 0.5
        d = c % spacing
        d = min(d, spacing - d)
        out.append(max(0.0, min(1.0, width / 2.0 + 0.5 - d)))
    return out


def grid_pixels(base, major, minor):
    size = TEX_SIZE
    major_cov = line_coverage(size, size, 6.0)
    minor_cov = line_coverage(size, size // 4, 2.0)
    rows = []
    for y in range(size):
        row = bytearray()
        for x in range(size):
            mi = max(minor_cov[x], minor_cov[y])
            ma = max(major_cov[x], major_cov[y])
            px = []
            for k in range(3):
                v = base[k] + (minor[k] - base[k]) * mi
                v = v + (major[k] - v) * ma
                px.append(int(round(v)))
            row += bytes(px)
        rows.append(bytes(row))
    return rows


def _paeth(a, b, c):
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    return b if pb <= pc else c


def filter_rows(rows, bpp=3):
    """PNG scanlines with the usual adaptive filter choice: each row gets the filter
    (None, Sub, Up, Average, Paeth) with the smallest sum of absolute residuals, which
    makes noisy textures compress far better than unfiltered rows."""
    out = []
    prev = bytes(len(rows[0]))
    for row in rows:
        n = len(row)
        left = bytes(bpp) + row[:n - bpp]
        up_left = bytes(bpp) + prev[:n - bpp]
        candidates = [
            row,
            bytes((row[i] - left[i]) & 255 for i in range(n)),
            bytes((row[i] - prev[i]) & 255 for i in range(n)),
            bytes((row[i] - ((left[i] + prev[i]) >> 1)) & 255 for i in range(n)),
            bytes((row[i] - _paeth(left[i], prev[i], up_left[i])) & 255 for i in range(n)),
        ]
        cost = [sum(b if b < 128 else 256 - b for b in c) for c in candidates]
        kind = cost.index(min(cost))
        out.append(bytes((kind,)) + candidates[kind])
        prev = row
    return out


def unfilter_rows(raw, width, height, bpp=3):
    """The pixel rows of decompressed PNG scanlines (the inverse of `filter_rows`)."""
    stride = width * bpp
    rows = []
    prev = bytearray(stride)
    for y in range(height):
        kind = raw[y * (stride + 1)]
        line = bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        for i in range(stride):
            a = line[i - bpp] if i >= bpp else 0
            b = prev[i]
            c = prev[i - bpp] if i >= bpp else 0
            if kind == 1:
                line[i] = (line[i] + a) & 255
            elif kind == 2:
                line[i] = (line[i] + b) & 255
            elif kind == 3:
                line[i] = (line[i] + ((a + b) >> 1)) & 255
            elif kind == 4:
                line[i] = (line[i] + _paeth(a, b, c)) & 255
        rows.append(bytes(line))
        prev = line
    return rows


def write_png(path, width, height, rows):
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    raw = b"".join(filter_rows(rows))
    png = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )
    with open(path, "wb") as f:
        f.write(png)


# ---------------------------------------------------------------------------
# Textures: PBR surfaces (stone, wood, grass, lava, gold, brick, concrete, tiles, metal,
# fabric)
# ---------------------------------------------------------------------------
#
# Each surface is grown from tileable procedural fields (periodic gradient noise, periodic
# Voronoi cells, splatted grass blades) into a height map, a linear albedo, roughness,
# metallic and, for lava, emission. From those the script writes the textures a PBR
# material needs, in the conventions glTF uses:
#
# * ``<name>_albedo.png``   base colour, sRGB
# * ``<name>_normal.png``   tangent-space normal map, OpenGL convention (green = image up),
#                           derived from the height map
# * ``<name>_orm.png``      packed occlusion (R, from the height map's cavities),
#                           roughness (G) and metallic (B), linear
# * ``<name>_emissive.png`` emission colour, sRGB (lava only)
#
# Every field wraps around at the texture's edges, so the textures tile without seams;
# the materials project them along the world axes with the triplanar shader, so they
# never stretch on scaled blocks and need no UVs.

PBR_SIZE = 512


class Noise:
    """Tileable 2D gradient (Perlin) noise: the lattice wraps every `px` cells along x and
    every `py` cells along y."""

    def __init__(self, name, px, py):
        rng = seeded(name)
        self.px, self.py = px, py
        self.grads = [[(math.cos(a), math.sin(a)) for a in
                       (rng.uniform(0.0, TAU) for _ in range(px))] for _ in range(py)]

    def at(self, x, y):
        """Noise at lattice coordinates (x, y), roughly in [-0.7, 0.7]."""
        ix, iy = math.floor(x), math.floor(y)
        fx, fy = x - ix, y - iy
        ix0, iy0 = ix % self.px, iy % self.py
        ix1, iy1 = (ix0 + 1) % self.px, (iy0 + 1) % self.py
        g = self.grads
        g00, g10, g01, g11 = g[iy0][ix0], g[iy0][ix1], g[iy1][ix0], g[iy1][ix1]
        n00 = g00[0] * fx + g00[1] * fy
        n10 = g10[0] * (fx - 1.0) + g10[1] * fy
        n01 = g01[0] * fx + g01[1] * (fy - 1.0)
        n11 = g11[0] * (fx - 1.0) + g11[1] * (fy - 1.0)
        sx = fx * fx * fx * (fx * (fx * 6.0 - 15.0) + 10.0)
        sy = fy * fy * fy * (fy * (fy * 6.0 - 15.0) + 10.0)
        a = n00 + (n10 - n00) * sx
        b = n01 + (n11 - n01) * sx
        return a + (b - a) * sy


def fbm_field(name, size, period, octaves, gain=0.5, stretch=(1, 1)):
    """A size x size tileable fractal noise field in about [-1, 1].

    `period` is the number of noise cells across the texture at the first octave;
    `stretch` multiplies it along x and y (integers, so the field still tiles), which
    makes streaks such as wood grain or brushed metal."""
    layers = []
    for o in range(octaves):
        f = 2 ** o
        px, py = period * f * stretch[0], period * f * stretch[1]
        layers.append((Noise(f"{name}/{o}", px, py), px / size, py / size,
                       gain ** o))
    total = sum(a for *_, a in layers)
    out = []
    for y in range(size):
        row = []
        for x in range(size):
            v = 0.0
            for noise, kx, ky, amp in layers:
                v += noise.at(x * kx, y * ky) * amp
            row.append(v / total * 1.6)
        out.append(row)
    return out


def voronoi_field(name, size, cells, jitter=0.85):
    """Tileable Voronoi cells: per pixel, (cell id, distance to the cell's border).

    `cells` x `cells` jittered sites wrap around the texture; the border distance is
    exact (distance to the nearest bisector), in cell units."""
    rng = seeded(name)
    sites = [[(0.5 + (rng.random() - 0.5) * jitter, 0.5 + (rng.random() - 0.5) * jitter)
              for _ in range(cells)] for _ in range(cells)]
    ids, edge = [], []
    for y in range(size):
        id_row, edge_row = [], []
        fy = (y + 0.5) / size * cells
        cy = int(fy)
        for x in range(size):
            fx = (x + 0.5) / size * cells
            cx = int(fx)
            near = []
            for dy in (-2, -1, 0, 1, 2):
                for dx in (-2, -1, 0, 1, 2):
                    gx, gy = cx + dx, cy + dy
                    sx, sy = sites[gy % cells][gx % cells]
                    px, py = gx + sx, gy + sy
                    near.append(((px - fx) ** 2 + (py - fy) ** 2, px, py, gx % cells,
                                 gy % cells))
            near.sort()
            _, ax, ay, ix, iy = near[0]
            best = 1e9
            for _, bx, by, _, _ in near[1:9]:
                dx, dy = bx - ax, by - ay
                length = math.sqrt(dx * dx + dy * dy)
                mx, my = (ax + bx) * 0.5, (ay + by) * 0.5
                best = min(best, ((mx - fx) * dx + (my - fy) * dy) / length)
            id_row.append(iy * cells + ix)
            edge_row.append(best)
        ids.append(id_row)
        edge.append(edge_row)
    return ids, edge


def smoothstep(e0, e1, x):
    t = max(0.0, min(1.0, (x - e0) / (e1 - e0)))
    return t * t * (3.0 - 2.0 * t)


def lerp(a, b, t):
    return a + (b - a) * t


def lerp3(a, b, t):
    return tuple(a[k] + (b[k] - a[k]) * t for k in range(3))


def box_blur(field, radius):
    """Tileable separable box blur (wraps at the edges)."""
    size = len(field)
    span = 2 * radius + 1

    def blur_rows(rows):
        out = []
        for row in rows:
            acc = sum(row[i % size] for i in range(-radius, radius + 1))
            new = []
            for x in range(size):
                new.append(acc / span)
                acc += row[(x + radius + 1) % size] - row[(x - radius) % size]
            out.append(new)
        return out

    rows = blur_rows(field)
    cols = blur_rows([list(c) for c in zip(*rows)])
    return [list(r) for r in zip(*cols)]


def cavity_occlusion(height, radius, strength):
    """Ambient occlusion from a height map: points below their surroundings are darker."""
    around = box_blur(height, radius)
    return [[max(0.0, min(1.0, 1.0 - strength * max(0.0, a - h)))
             for h, a in zip(hr, ar)] for hr, ar in zip(height, around)]


def srgb_byte(linear):
    c = max(0.0, min(1.0, linear))
    s = c * 12.92 if c <= 0.0031308 else 1.055 * c ** (1.0 / 2.4) - 0.055
    return int(round(s * 255.0))


def unit_byte(v):
    return int(round(max(0.0, min(1.0, v)) * 255.0))


def normal_rows(height, bump):
    """Tangent-space normal map rows from a tileable height map (OpenGL convention).

    `bump` is the height difference, in texels, of a height change of 1."""
    size = len(height)
    rows = []
    for y in range(size):
        up, down = height[(y - 1) % size], height[(y + 1) % size]
        here = height[y]
        row = bytearray()
        for x in range(size):
            dx = (here[(x + 1) % size] - here[(x - 1) % size]) * 0.5 * bump
            # Image rows run down, the normal's green axis points up the image.
            dy = (down[x] - up[x]) * 0.5 * bump
            nx, ny, nz = -dx, dy, 1.0
            inv = 1.0 / math.sqrt(nx * nx + ny * ny + nz * nz)
            row += bytes((unit_byte(nx * inv * 0.5 + 0.5), unit_byte(ny * inv * 0.5 + 0.5),
                          unit_byte(nz * inv * 0.5 + 0.5)))
        rows.append(bytes(row))
    return rows


def color_rows(color, encode):
    return [b"".join(bytes(encode(c) for c in px) for px in row) for row in color]


class Surface:
    """The fields of one PBR surface, size x size, linear values."""

    def __init__(self, size):
        self.size = size
        self.height = [[0.0] * size for _ in range(size)]
        self.albedo = [[(0.0, 0.0, 0.0)] * size for _ in range(size)]
        self.roughness = [[1.0] * size for _ in range(size)]
        self.metallic = [[0.0] * size for _ in range(size)]
        self.emissive = None


def surface_stone(size):
    """Cobblestones: rounded stones of varied greys set in sandy mortar."""
    s = Surface(size)
    ids, edge = voronoi_field("stone/cells", size, 5)
    detail = fbm_field("stone/detail", size, 8, 5)
    blotch = fbm_field("stone/blotch", size, 3, 3)
    grit = fbm_field("stone/grit", size, 64, 2)
    speckle = fbm_field("stone/speckle", size, 128, 1)
    rng = seeded("stone/tones")
    tones = []
    for _ in range(25):
        g = rng.uniform(0.16, 0.38)
        warm = rng.uniform(-0.02, 0.035)
        tones.append(((g + warm, g + warm * 0.4, g - warm * 0.6), rng.uniform(0.0, 1.0)))
    mortar = (0.20, 0.185, 0.16)
    for y in range(size):
        for x in range(size):
            e = edge[y][x] + detail[y][x] * 0.035
            stone = smoothstep(0.035, 0.09, e)
            tone, bump = tones[ids[y][x]]
            dome = math.sqrt(max(0.0, min(1.0, (e - 0.035) / 0.25)))
            d = detail[y][x]
            h_stone = 0.45 + 0.35 * dome + 0.16 * d + 0.05 * bump + 0.05 * grit[y][x]
            h_mortar = 0.12 + 0.04 * grit[y][x]
            s.height[y][x] = lerp(h_mortar, h_stone, stone)
            # Worn edges and pits are darker; mineral speckles break up each stone.
            shade = (0.78 + 0.3 * d + 0.12 * blotch[y][x] + 0.1 * speckle[y][x]
                     + 0.06 * grit[y][x]) * (0.72 + 0.28 * smoothstep(0.035, 0.16, e))
            stone_c = tuple(c * shade for c in tone)
            mortar_c = tuple(c * (0.9 + 0.2 * grit[y][x]) for c in mortar)
            s.albedo[y][x] = lerp3(mortar_c, stone_c, stone)
            s.roughness[y][x] = lerp(0.96, 0.74 - 0.08 * dome + 0.06 * d, stone)
    return s, 7.0


def surface_wood(size):
    """Wood floor planks: eight rows of staggered boards with grain, knots and seams."""
    s = Surface(size)
    rows = 8
    boards = 2  # boards per row across the texture
    grain = fbm_field("wood/grain", size, 2, 4, stretch=(1, 24))
    warp = fbm_field("wood/warp", size, 4, 3)
    fine = fbm_field("wood/fine", size, 8, 3, stretch=(1, 32))
    rng = seeded("wood/boards")
    offsets = [rng.random() for _ in range(rows)]
    tints = [[(rng.uniform(0.75, 1.15), rng.uniform(-0.03, 0.03), rng.uniform(0.0, 20.0))
              for _ in range(boards)] for _ in range(rows)]
    light = (0.43, 0.25, 0.11)
    dark = (0.22, 0.11, 0.045)
    for y in range(size):
        v = (y + 0.5) / size * rows
        r = int(v)
        across = v - r  # 0..1 across the board
        for x in range(size):
            u = ((x + 0.5) / size - offsets[r]) % 1.0 * boards
            b = int(u)
            along = u - b
            tint, hue, phase = tints[r][b]
            # Growth rings seen from the side: stretched bands that wander along the board.
            ring = across * 3.0 + phase + warp[y][x] * 0.6 + grain[y][x] * 2.0
            band = 0.5 + 0.5 * math.sin(ring * TAU)
            band = band ** 3
            streak = fine[y][x]
            t = max(0.0, min(1.0, 0.35 + 0.45 * band + 0.25 * streak))
            c = lerp3(light, dark, t)
            c = (c[0] * tint * (1 + hue), c[1] * tint, c[2] * tint * (1 - hue))
            # Seams: a groove at each board's long edges and ends.
            side = min(across, 1.0 - across) * size / rows
            end = min(along, 1.0 - along) * size / boards
            groove = min(smoothstep(0.6, 2.2, side), smoothstep(0.6, 2.2, end))
            s.albedo[y][x] = tuple(ch * (0.35 + 0.65 * groove) for ch in c)
            s.height[y][x] = 0.15 + 0.85 * groove - 0.06 * band + 0.03 * streak
            s.roughness[y][x] = lerp(0.9, 0.5 + 0.12 * t, groove)
    return s, 4.0


def surface_grass(size):
    """Lawn seen from above: thousands of overlapping blades over darker undergrowth."""
    s = Surface(size)
    clumps = fbm_field("grass/clumps", size, 4, 4)
    soil = fbm_field("grass/soil", size, 16, 3)
    top = [[-1.0] * size for _ in range(size)]
    for y in range(size):
        for x in range(size):
            k = 0.5 + 0.5 * clumps[y][x]
            s.albedo[y][x] = (0.035 + 0.02 * soil[y][x], 0.065 + 0.03 * k, 0.018)
            s.height[y][x] = 0.0
            s.roughness[y][x] = 0.95
    rng = seeded("grass/blades")
    count = int(9000 * (size / 512) ** 2)
    palette = [(0.10, 0.24, 0.035), (0.16, 0.32, 0.05), (0.22, 0.36, 0.07),
               (0.30, 0.38, 0.10), (0.07, 0.17, 0.03)]
    for _ in range(count):
        x0, y0 = rng.random() * size, rng.random() * size
        k = 0.5 + 0.5 * clumps[int(y0)][int(x0)]
        angle = rng.uniform(0.0, TAU)
        length = rng.uniform(6.0, 16.0) * size / 512 * (0.7 + 0.6 * k)
        width = rng.uniform(0.9, 1.6) * size / 512
        base = palette[rng.randrange(len(palette))]
        dry = rng.random() < 0.06
        if dry:
            base = (0.36, 0.32, 0.12)
        lift = rng.uniform(0.3, 1.0)
        dx, dy = math.cos(angle), math.sin(angle)
        steps = int(length * 2) + 1
        for i in range(steps):
            t = i / max(1, steps - 1)
            h = lift * (0.25 + 0.75 * t)
            w = width * (1.0 - 0.7 * t)
            cxp, cyp = x0 + dx * length * t, y0 + dy * length * t
            r = int(math.ceil(w))
            for oy in range(-r, r + 1):
                for ox in range(-r, r + 1):
                    px, py = int(cxp) + ox, int(cyp) + oy
                    dist = math.hypot(px + 0.5 - cxp, py + 0.5 - cyp)
                    if dist > w:
                        continue
                    px, py = px % size, py % size
                    if h <= top[py][px]:
                        continue
                    top[py][px] = h
                    # Blade tips catch more light; the midrib is a touch lighter.
                    shade = (0.7 + 0.45 * t) * (1.08 - 0.25 * dist / max(w, 1e-3))
                    s.albedo[py][px] = tuple(c * shade for c in base)
                    s.height[py][px] = 0.2 + 0.8 * h
                    s.roughness[py][px] = 0.78 if not dry else 0.88
    return s, 5.0


def surface_lava(size):
    """Cooling lava: dark basalt crust plates split by glowing molten cracks."""
    s = Surface(size)
    ids, edge = voronoi_field("lava/plates", size, 4, jitter=0.9)
    wobble = fbm_field("lava/wobble", size, 6, 4)
    rough = fbm_field("lava/rough", size, 16, 4)
    heat = fbm_field("lava/heat", size, 3, 3)
    rng = seeded("lava/plates/tilt")
    plates = [rng.uniform(0.0, 1.0) for _ in range(16)]
    s.emissive = [[(0.0, 0.0, 0.0)] * size for _ in range(size)]
    for y in range(size):
        for x in range(size):
            e = edge[y][x] + wobble[y][x] * 0.09
            hot = 0.5 + 0.5 * heat[y][x]
            crust = smoothstep(0.03, 0.10 + 0.05 * hot, e)
            r = rough[y][x]
            s.height[y][x] = lerp(0.0, 0.55 + 0.25 * smoothstep(0.0, 0.4, e)
                                  + 0.15 * r + 0.05 * plates[ids[y][x]], crust)
            basalt = 0.035 + 0.02 * r
            s.albedo[y][x] = lerp3((0.32, 0.07, 0.015), (basalt, basalt * 0.9, basalt * 0.85),
                                   crust)
            s.roughness[y][x] = lerp(0.45, 0.88 + 0.08 * r, crust)
            # Molten rock glows white-orange in the middle of a crack, deep red at its edge,
            # and the crust right beside it is still faintly hot.
            core = 1.0 - smoothstep(0.0, 0.07 + 0.04 * hot, e)
            rim = (1.0 - smoothstep(0.03, 0.22, e)) * 0.12 * hot
            glow = lerp3((0.55, 0.06, 0.005), (1.0, 0.55, 0.12), core)
            g = max(core, rim)
            s.emissive[y][x] = tuple(c * g for c in glow)
    return s, 8.0


def surface_gold(size):
    """Polished gold: faint brushing and smudges that vary the shine."""
    s = Surface(size)
    brush = fbm_field("gold/brush", size, 2, 4, stretch=(1, 48))
    smudge = fbm_field("gold/smudge", size, 3, 4)
    dents = fbm_field("gold/dents", size, 6, 3)
    for y in range(size):
        for x in range(size):
            b, m = brush[y][x], smudge[y][x]
            k = 1.0 + 0.03 * m
            s.albedo[y][x] = (min(1.0, 1.0 * k), 0.77 * k, 0.33 * k)
            s.metallic[y][x] = 1.0
            s.roughness[y][x] = max(0.05, 0.26 + 0.07 * b + 0.09 * max(0.0, m))
            s.height[y][x] = 0.5 + 0.08 * dents[y][x] + 0.04 * b
    return s, 2.0


def surface_brick(size):
    """Red brick in running bond: 16 courses of four bricks per repeat, each brick its own
    shade, with worn edges and chips, set in recessed grey mortar."""
    s = Surface(size)
    courses, per_row = 16, 4
    detail = fbm_field("brick/detail", size, 16, 4)
    blotch = fbm_field("brick/blotch", size, 4, 3)
    grit = fbm_field("brick/grit", size, 96, 1)
    rng = seeded("brick/bricks")
    tones = {}
    for r in range(courses):
        for b in range(per_row):
            red = rng.uniform(0.22, 0.42)
            tones[(r, b)] = ((red, red * rng.uniform(0.30, 0.42), red * rng.uniform(0.20, 0.30)),
                             rng.uniform(-0.05, 0.05))
    mortar = (0.30, 0.29, 0.27)
    joint = 0.07  # mortar half-width, in brick heights
    for y in range(size):
        v = (y + 0.5) / size * courses
        r = int(v)
        across = v - r
        shift = 0.5 if r % 2 else 0.0
        for x in range(size):
            u = ((x + 0.5) / size * per_row + shift) % per_row
            b = int(u)
            along = u - b
            # Distance to the nearest joint, in brick heights (bricks are 4x as long).
            edge = min(across, 1.0 - across, min(along, 1.0 - along) * 4.0 / (per_row / 4.0))
            e = edge + detail[y][x] * 0.035
            brick = smoothstep(joint, joint + 0.05, e)
            tone, lift = tones[(r, b)]
            d = detail[y][x]
            shade = (0.85 + 0.25 * d + 0.12 * blotch[y][x] + 0.08 * grit[y][x])
            brick_c = tuple(c * shade for c in tone)
            mortar_c = tuple(c * (0.9 + 0.15 * grit[y][x]) for c in mortar)
            s.albedo[y][x] = lerp3(mortar_c, brick_c, brick)
            bevel = smoothstep(joint, joint + 0.25, e)
            s.height[y][x] = lerp(0.1 + 0.05 * grit[y][x],
                                  0.55 + 0.25 * bevel + 0.1 * d + lift, brick)
            s.roughness[y][x] = lerp(0.95, 0.82 + 0.1 * d, brick)
    return s, 6.0


def surface_concrete(size):
    """Poured concrete: cloudy grey with darker patches, fine aggregate and air pores."""
    s = Surface(size)
    cloud = fbm_field("concrete/cloud", size, 3, 5)
    stain = fbm_field("concrete/stain", size, 6, 3)
    sand = fbm_field("concrete/sand", size, 128, 1)
    pores = fbm_field("concrete/pores", size, 48, 2)
    for y in range(size):
        for x in range(size):
            c, st, sd = cloud[y][x], stain[y][x], sand[y][x]
            pore = smoothstep(0.45, 0.62, pores[y][x])
            g = 0.30 + 0.05 * c - 0.04 * max(0.0, st) + 0.025 * sd
            g *= 1.0 - 0.5 * pore
            s.albedo[y][x] = (g * 0.99, g * 0.98, g * 0.95)
            s.height[y][x] = 0.6 + 0.08 * c + 0.06 * sd - 0.5 * pore
            s.roughness[y][x] = min(1.0, 0.82 + 0.06 * c + 0.05 * sd + 0.1 * pore)
    return s, 4.0


def surface_tiles(size):
    """Glazed ceramic floor tiles: four by four per repeat, each slightly off-white and
    tilted, glossy, in rough grout."""
    s = Surface(size)
    n = 4
    wave = fbm_field("tiles/wave", size, 4, 3)
    speck = fbm_field("tiles/speck", size, 64, 1)
    grime = fbm_field("tiles/grime", size, 8, 3)
    rng = seeded("tiles/tiles")
    tiles = {(i, j): (rng.uniform(0.66, 0.74), rng.uniform(-0.02, 0.02),
                      rng.uniform(-1.0, 1.0), rng.uniform(-1.0, 1.0))
             for i in range(n) for j in range(n)}
    grout = (0.20, 0.19, 0.17)
    for y in range(size):
        v = (y + 0.5) / size * n
        j = int(v)
        fy = v - j
        for x in range(size):
            u = (x + 0.5) / size * n
            i = int(u)
            fx = u - i
            edge = min(fx, 1.0 - fx, fy, 1.0 - fy) * size / n  # texels to the grout line
            tile = smoothstep(2.0, 4.5, edge)
            g, warm, tx, ty = tiles[(i, j)]
            g *= 1.0 + 0.015 * wave[y][x] + 0.01 * speck[y][x]
            tile_c = (g + warm, g + warm * 0.5, g - warm * 0.3)
            grout_c = tuple(c * (0.85 + 0.2 * grime[y][x]) for c in grout)
            s.albedo[y][x] = lerp3(grout_c, tile_c, tile)
            # Each tile is set a touch off level; its rounded edge drops into the grout.
            tilt = 0.04 * (tx * (fx - 0.5) + ty * (fy - 0.5))
            round_edge = smoothstep(1.0, 9.0, edge)
            s.height[y][x] = lerp(0.1, 0.65 + 0.3 * round_edge + tilt + 0.01 * wave[y][x], tile)
            s.roughness[y][x] = lerp(0.92, 0.12 + 0.05 * max(0.0, grime[y][x]), tile)
    return s, 5.0


def surface_metal(size):
    """Brushed steel: fine brushing along one direction, a few scratches and smudges."""
    s = Surface(size)
    brush = fbm_field("metal/brush", size, 2, 5, stretch=(1, 64))
    smudge = fbm_field("metal/smudge", size, 3, 4)
    for y in range(size):
        for x in range(size):
            b, m = brush[y][x], smudge[y][x]
            k = 1.0 + 0.04 * b
            s.albedo[y][x] = (0.56 * k, 0.57 * k, 0.58 * k)
            s.metallic[y][x] = 1.0
            s.roughness[y][x] = max(0.08, 0.34 + 0.08 * b + 0.12 * max(0.0, m))
            s.height[y][x] = 0.5 + 0.06 * b
    rng = seeded("metal/scratches")
    for _ in range(int(60 * size / 512)):
        x0, y0 = rng.random() * size, rng.random() * size
        angle = rng.uniform(-0.5, 0.5) + (math.pi if rng.random() < 0.5 else 0.0)
        length = rng.uniform(20.0, 120.0) * size / 512
        dx, dy = math.cos(angle), math.sin(angle)
        for i in range(int(length * 2)):
            t = i * 0.5
            px, py = int(x0 + dx * t) % size, int(y0 + dy * t) % size
            s.height[py][px] -= 0.12
            s.roughness[py][px] = min(1.0, s.roughness[py][px] + 0.15)
    return s, 2.0


def surface_fabric(size):
    """Woven cotton: a plain weave of slightly uneven threads in deep blue."""
    s = Surface(size)
    threads = 48  # per repeat, each way
    slub = fbm_field("fabric/slub", size, 8, 3, stretch=(1, 6))
    slub2 = fbm_field("fabric/slub2", size, 8, 3, stretch=(6, 1))
    fuzz = fbm_field("fabric/fuzz", size, 128, 1)
    warp_c, weft_c = (0.045, 0.07, 0.16), (0.06, 0.085, 0.19)
    for y in range(size):
        v = (y + 0.5) / size * threads
        j = int(v)
        fy = v - j
        for x in range(size):
            u = (x + 0.5) / size * threads
            i = int(u)
            fx = u - i
            # Plain weave: the warp (along y) is on top where i + j is even.
            warp_on_top = (i + j) % 2 == 0
            warp_h = math.sin(math.pi * fx) * (0.9 + 0.2 * slub[y][x])
            weft_h = math.sin(math.pi * fy) * (0.9 + 0.2 * slub2[y][x])
            # Each thread arches over the crossing it covers.
            if warp_on_top:
                h = 0.5 + 0.5 * warp_h * (0.6 + 0.4 * math.sin(math.pi * fy))
                c = warp_c
                shade = 0.75 + 0.35 * warp_h
            else:
                h = 0.5 + 0.5 * weft_h * (0.6 + 0.4 * math.sin(math.pi * fx))
                c = weft_c
                shade = 0.75 + 0.35 * weft_h
            shade *= 1.0 + 0.06 * fuzz[y][x]
            s.albedo[y][x] = tuple(ch * shade for ch in c)
            s.height[y][x] = h
            s.roughness[y][x] = 0.9 + 0.06 * fuzz[y][x]
    return s, 3.0


SURFACES = {
    "stone": surface_stone,
    "wood": surface_wood,
    "grass": surface_grass,
    "lava": surface_lava,
    "gold": surface_gold,
    "brick": surface_brick,
    "concrete": surface_concrete,
    "tiles": surface_tiles,
    "metal": surface_metal,
    "fabric": surface_fabric,
}


def surface_textures(name, make, size):
    """The texture files (name -> PNG rows) of one PBR surface."""
    surface, bump = make(size)
    occlusion = cavity_occlusion(surface.height, max(2, size // 64), 2.2)
    files = {
        f"{name}_albedo.png": color_rows(surface.albedo, srgb_byte),
        f"{name}_normal.png": normal_rows(surface.height, bump),
        f"{name}_orm.png": [
            bytes(b for o, r, m in zip(orow, rrow, mrow)
                  for b in (unit_byte(o), unit_byte(r), unit_byte(m)))
            for orow, rrow, mrow in zip(occlusion, surface.roughness, surface.metallic)
        ],
    }
    if surface.emissive is not None:
        files[f"{name}_emissive.png"] = color_rows(surface.emissive, srgb_byte)
    return files


# ---------------------------------------------------------------------------
# Materials (.material.ron)
# ---------------------------------------------------------------------------


def fmt(v):
    s = f"{v:.3f}".rstrip("0")
    return s + "0" if s.endswith(".") else s


def tup(values):
    return "(" + ", ".join(fmt(v) for v in values) + ")"


def grid_material(color_name, texture):
    return (
        f"// Starter Content: {color_name} prototype grid (1 m squares, projected in world space\n"
        f"// by the triplanar shader, so scaled boxes keep 1 m squares). CC0.\n"
        "(\n"
        "  base_color: (1.0, 1.0, 1.0, 1.0),\n"
        "  metallic: 0.0,\n"
        "  roughness: 0.8,\n"
        f'  base_color_texture: "{PROJECT_PREFIX}/textures/{texture}",\n'
        '  shader: "builtin:triplanar",\n'
        '  shader_params: { "scale": (1.0, 1.0, 1.0, 1.0), "sharpness": (8.0, 8.0, 8.0, 8.0) },\n'
        ")\n"
    )


def textured_material(comment, name, scale, emissive_strength=None, layers=None):
    """A PBR material on the `name` surface textures, projected along the world axes."""
    tex = f"{PROJECT_PREFIX}/textures/{name}"
    lines = [
        f"// Starter Content: {comment}. CC0.",
        "// Procedural tiling PBR textures (base colour, normal, occlusion-roughness-metallic)",
        "// projected in world space by the triplanar shader, so scaled blocks never stretch",
        f"// them ({fmt(1.0 / scale)} m per repeat). Metallic and roughness come from the ORM",
        "// texture; the factors below multiply it.",
        "(",
        "  base_color: (1.0, 1.0, 1.0, 1.0),",
        "  metallic: 1.0,",
        "  roughness: 1.0,",
    ]
    if emissive_strength:
        lines.append("  emissive: (1.0, 1.0, 1.0),")
        lines.append(f"  emissive_strength: {fmt(emissive_strength)},")
    lines += [
        f'  base_color_texture: "{tex}_albedo.png",',
        f'  metallic_roughness_texture: "{tex}_orm.png",',
        f'  normal_texture: "{tex}_normal.png",',
        f'  occlusion_texture: "{tex}_orm.png",',
    ]
    if emissive_strength:
        lines.append(f'  emissive_texture: "{tex}_emissive.png",')
    if layers:
        lines.append(f"  layers: {layers},")
    lines += [
        '  shader: "builtin:triplanar",',
        f'  shader_params: {{ "scale": {tup((scale,) * 4)}, "sharpness": (6.0, 6.0, 6.0, 6.0) }},',
        ")",
    ]
    return "\n".join(lines) + "\n"


MATERIALS = {
    "prototype_dark.material.ron": grid_material("dark", "grid_dark.png"),
    "prototype_light.material.ron": grid_material("light", "grid_light.png"),
    "prototype_orange.material.ron": grid_material("orange", "grid_orange.png"),
    "prototype_green.material.ron": grid_material("green", "grid_green.png"),
    "prototype_blue.material.ron": grid_material("blue", "grid_blue.png"),
    "gold.material.ron": textured_material("polished gold", "gold", 1.0),
    "lava.material.ron": textured_material(
        "cooling lava (glowing cracks; pairs well with bloom)", "lava", 0.5,
        emissive_strength=4.0),
    "grass.material.ron": textured_material("lawn grass", "grass", 1.0),
    "stone.material.ron": textured_material("cobblestones", "stone", 0.5),
    "wood.material.ron": textured_material("wooden floor planks", "wood", 0.5),
    "brick.material.ron": textured_material("red brick in running bond", "brick", 1.0),
    "concrete.material.ron": textured_material("poured concrete", "concrete", 0.5),
    "tiles.material.ron": textured_material("glazed floor tiles", "tiles", 1.0),
    "metal.material.ron": textured_material("brushed steel", "metal", 1.0),
    "fabric.material.ron": textured_material(
        "woven cotton (with a soft sheen)", "fabric", 4.0,
        layers="(sheen_color: (0.3, 0.32, 0.45), sheen_roughness: 0.6)"),
}

# ---------------------------------------------------------------------------
# Models: a tiny mesh builder and a glb writer
# ---------------------------------------------------------------------------


def v_add(a, b):
    return (a[0] + b[0], a[1] + b[1], a[2] + b[2])


def v_sub(a, b):
    return (a[0] - b[0], a[1] - b[1], a[2] - b[2])


def v_scale(a, s):
    return (a[0] * s, a[1] * s, a[2] * s)


def v_dot(a, b):
    return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]


def v_cross(a, b):
    return (a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0])


def v_len(a):
    return math.sqrt(v_dot(a, a))


def v_norm(a):
    length = v_len(a)
    return (0.0, 1.0, 0.0) if length < 1e-12 else v_scale(a, 1.0 / length)


class Mesh:
    """Triangles grouped by material (one glTF primitive per material)."""

    def __init__(self, name):
        self.name = name
        self.materials = []  # (name, base rgb, metallic, roughness, emissive rgb or None)
        self.prims = []  # per material: {"pos": [], "nrm": [], "idx": []}

    def material(self, name, rgb, metallic, roughness, emissive=None):
        self.materials.append((name, rgb, metallic, roughness, emissive))
        self.prims.append({"pos": [], "nrm": [], "idx": []})
        return len(self.materials) - 1

    def vertex(self, mat, p, n):
        prim = self.prims[mat]
        prim["pos"].append(tuple(p))
        prim["nrm"].append(v_norm(n))
        return len(prim["pos"]) - 1

    def tri_idx(self, mat, a, b, c):
        """Adds a triangle by vertex indices, wound to agree with its vertex normals."""
        prim = self.prims[mat]
        p = prim["pos"]
        cross = v_cross(v_sub(p[b], p[a]), v_sub(p[c], p[a]))
        if v_len(cross) < 1e-10:
            return  # degenerate (e.g. on a lathe axis)
        nsum = v_add(v_add(prim["nrm"][a], prim["nrm"][b]), prim["nrm"][c])
        if v_dot(cross, nsum) < 0:
            b, c = c, b
        prim["idx"] += [a, b, c]

    def face(self, mat, pts, hint):
        """A flat convex polygon (fan) whose normal points along `hint`."""
        n = (0.0, 0.0, 0.0)
        for i in range(len(pts)):  # Newell's method
            a, b = pts[i], pts[(i + 1) % len(pts)]
            n = v_add(n, ((a[1] - b[1]) * (a[2] + b[2]), (a[2] - b[2]) * (a[0] + b[0]),
                          (a[0] - b[0]) * (a[1] + b[1])))
        if v_len(n) < 1e-12:
            return
        if v_dot(n, hint) < 0:
            n = v_scale(n, -1.0)
        idx = [self.vertex(mat, p, n) for p in pts]
        for i in range(1, len(idx) - 1):
            self.tri_idx(mat, idx[0], idx[i], idx[i + 1])

    def face_out(self, mat, pts, center):
        """A flat face oriented away from `center`."""
        c = v_scale(pts[0], 0.0)
        for p in pts:
            c = v_add(c, p)
        c = v_scale(c, 1.0 / len(pts))
        self.face(mat, pts, v_sub(c, center))

    def translate(self, d):
        for prim in self.prims:
            prim["pos"] = [v_add(p, d) for p in prim["pos"]]

    def bounds(self):
        pts = [p for prim in self.prims for p in prim["pos"]]
        lo = tuple(min(p[k] for p in pts) for k in range(3))
        hi = tuple(max(p[k] for p in pts) for k in range(3))
        return lo, hi

    def center_pivot(self):
        lo, hi = self.bounds()
        self.translate(tuple(-(lo[k] + hi[k]) / 2.0 for k in range(3)))

    def bottom_pivot(self):
        lo, hi = self.bounds()
        self.translate((-(lo[0] + hi[0]) / 2.0, -lo[1], -(lo[2] + hi[2]) / 2.0))


def axis_frame(axis):
    """Maps lathe coordinates (radial x, radial y, height) to 3D for an axis."""
    if axis == "y":
        return lambda a, b, h: (a, h, b)
    if axis == "z":
        return lambda a, b, h: (a, b, h)
    if axis == "x":
        return lambda a, b, h: (h, a, b)
    raise ValueError(axis)


def lathe(mesh, mat, profile, segments, axis="y", center=(0.0, 0.0, 0.0), smooth=True,
          angle0=0.0):
    """Revolves a profile [(radius, height)] around an axis.

    The profile runs from the top (largest height) outward and down to the bottom, so a
    segment's outward normal is its direction turned +90 degrees in the (r, h) plane.
    Normals are smooth around the axis (unless `smooth` is False: flat facets) and hard
    between profile segments."""
    to3 = axis_frame(axis)
    for s in range(len(profile) - 1):
        (r0, h0), (r1, h1) = profile[s], profile[s + 1]
        dr, dh = r1 - r0, h1 - h0
        length = math.hypot(dr, dh)
        if length < 1e-12:
            continue
        nr, nh = -dh / length, dr / length
        ring = []
        for k in range(segments + 1):
            a = angle0 + TAU * k / segments
            ca, sa = math.cos(a), math.sin(a)
            ring.append((ca, sa))
        for k in range(segments):
            (c0, s0), (c1, s1) = ring[k], ring[k + 1]
            p00 = v_add(center, to3(r0 * c0, r0 * s0, h0))
            p01 = v_add(center, to3(r0 * c1, r0 * s1, h0))
            p10 = v_add(center, to3(r1 * c0, r1 * s0, h1))
            p11 = v_add(center, to3(r1 * c1, r1 * s1, h1))
            if smooth:
                n0 = to3(nr * c0, nr * s0, nh)
                n1 = to3(nr * c1, nr * s1, nh)
                a = mesh.vertex(mat, p00, n0)
                b = mesh.vertex(mat, p01, n1)
                c = mesh.vertex(mat, p10, n0)
                d = mesh.vertex(mat, p11, n1)
                mesh.tri_idx(mat, a, b, d)
                mesh.tri_idx(mat, a, d, c)
            else:
                cm, sm = (c0 + c1) / 2.0, (s0 + s1) / 2.0
                hint = to3(nr * cm, nr * sm, nh)
                pts = [p00, p01, p11, p10]
                # Drop the repeated point of a quad that touches the axis.
                uniq = []
                for p in pts:
                    if not uniq or v_len(v_sub(p, uniq[-1])) > 1e-9:
                        uniq.append(p)
                if len(uniq) > 1 and v_len(v_sub(uniq[0], uniq[-1])) < 1e-9:
                    uniq.pop()
                if len(uniq) >= 3:
                    mesh.face(mat, uniq, hint)


def box(mesh, mat, lo, hi):
    c = v_scale(v_add(lo, hi), 0.5)
    obox(mesh, mat, c, ((1, 0, 0), (0, 1, 0), (0, 0, 1)),
         ((hi[0] - lo[0]) / 2, (hi[1] - lo[1]) / 2, (hi[2] - lo[2]) / 2))


def obox(mesh, mat, center, axes, half):
    """An oriented box: three unit axes and half extents along them."""
    ex = [v_scale(axes[k], half[k]) for k in range(3)]

    def corner(sx, sy, sz):
        return v_add(center, v_add(v_scale(ex[0], sx), v_add(v_scale(ex[1], sy),
                                                             v_scale(ex[2], sz))))

    for k in range(3):
        for sign in (-1, 1):
            u, w = (k + 1) % 3, (k + 2) % 3
            pts = []
            for su, sw in ((-1, -1), (1, -1), (1, 1), (-1, 1)):
                s = [0, 0, 0]
                s[k], s[u], s[w] = sign, su, sw
                pts.append(corner(*s))
            mesh.face(mat, pts, v_scale(axes[k], sign))


def icosphere(subdiv):
    t = (1.0 + math.sqrt(5.0)) / 2.0
    verts = [v_norm(v) for v in [
        (-1, t, 0), (1, t, 0), (-1, -t, 0), (1, -t, 0), (0, -1, t), (0, 1, t), (0, -1, -t),
        (0, 1, -t), (t, 0, -1), (t, 0, 1), (-t, 0, -1), (-t, 0, 1)]]
    faces = [(0, 11, 5), (0, 5, 1), (0, 1, 7), (0, 7, 10), (0, 10, 11), (1, 5, 9), (5, 11, 4),
             (11, 10, 2), (10, 7, 6), (7, 1, 8), (3, 9, 4), (3, 4, 2), (3, 2, 6), (3, 6, 8),
             (3, 8, 9), (4, 9, 5), (2, 4, 11), (6, 2, 10), (8, 6, 7), (9, 8, 1)]
    for _ in range(subdiv):
        cache, new_faces = {}, []

        def mid(a, b):
            key = (min(a, b), max(a, b))
            if key not in cache:
                verts.append(v_norm(v_scale(v_add(verts[a], verts[b]), 0.5)))
                cache[key] = len(verts) - 1
            return cache[key]

        for a, b, c in faces:
            ab, bc, ca = mid(a, b), mid(b, c), mid(c, a)
            new_faces += [(a, ab, ca), (b, bc, ab), (c, ca, bc), (ab, bc, ca)]
        faces = new_faces
    return verts, faces


def sphere(mesh, mat, center, radius, subdiv=2):
    verts, faces = icosphere(subdiv)
    idx = [mesh.vertex(mat, v_add(center, v_scale(v, radius)), v) for v in verts]
    for a, b, c in faces:
        mesh.tri_idx(mat, idx[a], idx[b], idx[c])


def torus(mesh, mat, center, major, minor, nu, nv):
    """A torus around the Z axis (ring in the XY plane), smooth."""
    grid = []
    for i in range(nu):
        u = TAU * i / nu
        row = []
        for j in range(nv):
            v = TAU * j / nv
            n = (math.cos(v) * math.cos(u), math.cos(v) * math.sin(u), math.sin(v))
            p = ((major + minor * math.cos(v)) * math.cos(u),
                 (major + minor * math.cos(v)) * math.sin(u), minor * math.sin(v))
            row.append(mesh.vertex(mat, v_add(center, p), n))
        grid.append(row)
    for i in range(nu):
        for j in range(nv):
            a, b = grid[i][j], grid[(i + 1) % nu][j]
            c, d = grid[i][(j + 1) % nv], grid[(i + 1) % nu][(j + 1) % nv]
            mesh.tri_idx(mat, a, b, d)
            mesh.tri_idx(mat, a, d, c)


def prism(mesh, mat, outline, z0, z1, top_scale=1.0):
    """Extrudes a star-shaped (from its centroid) 2D outline in XY from z0 to z1; the z1 cap
    is scaled by `top_scale` about the centroid (a chamfered, embossed look)."""
    cx = sum(p[0] for p in outline) / len(outline)
    cy = sum(p[1] for p in outline) / len(outline)
    top = [(cx + (x - cx) * top_scale, cy + (y - cy) * top_scale) for x, y in outline]
    up = 1.0 if z1 > z0 else -1.0
    for z, pts, n in ((z1, top, (0, 0, up)), (z0, outline, (0, 0, -up))):
        center = mesh.vertex(mat, (cx, cy, z), n)
        ring = [mesh.vertex(mat, (x, y, z), n) for x, y in pts]
        for i in range(len(ring)):
            mesh.tri_idx(mat, center, ring[i], ring[(i + 1) % len(ring)])
    centre3 = (cx, cy, (z0 + z1) / 2)
    for i in range(len(outline)):
        j = (i + 1) % len(outline)
        (ax, ay), (bx, by) = outline[i], outline[j]
        (tx, ty), (ux, uy) = top[i], top[j]
        mesh.face_out(mat, [(ax, ay, z0), (bx, by, z0), (ux, uy, z1), (tx, ty, z1)], centre3)


# --- the nine models ---------------------------------------------------------

GOLD = ("gold", (1.0, 0.78, 0.25), 1.0, 0.3, None)


def model_coin():
    m = Mesh("coin")
    gold = m.material(*GOLD)
    # Bevelled disc with a raised rim, faces toward +-Z (axis Z).
    profile = [(0.0, 0.018), (0.212, 0.018), (0.235, 0.04), (0.27, 0.04), (0.3, 0.022),
               (0.3, -0.022), (0.27, -0.04), (0.235, -0.04), (0.212, -0.018), (0.0, -0.018)]
    lathe(m, gold, profile, 48, axis="z")
    # Embossed five-pointed star on both faces.
    star = []
    for k in range(10):
        a = math.pi / 2 + TAU * k / 10
        r = 0.13 if k % 2 == 0 else 0.055
        star.append((r * math.cos(a), r * math.sin(a)))
    prism(m, gold, star, 0.01, 0.038, top_scale=0.72)
    prism(m, gold, star, -0.01, -0.038, top_scale=0.72)
    m.bottom_pivot()
    return m


def model_gem():
    m = Mesh("gem")
    mat = m.material("gem", (0.1, 0.75, 1.0), 0.1, 0.08, (0.02, 0.18, 0.28))
    top, girdle_hi, girdle_lo, mid_y, culet = 0.25, 0.1, 0.075, -0.07, -0.25
    table = [(0.12 * math.cos(TAU * i / 8 + TAU / 16), top, 0.12 * math.sin(TAU * i / 8 + TAU / 16))
             for i in range(8)]

    def ring(r, y, count, off):
        return [(r * math.cos(TAU * i / count + off), y, r * math.sin(TAU * i / count + off))
                for i in range(count)]

    g_hi = ring(0.22, girdle_hi, 16, 0.0)
    g_lo = ring(0.22, girdle_lo, 16, 0.0)
    mid = ring(0.12, mid_y, 8, TAU / 16)
    c = (0.0, 0.0, 0.0)
    m.face_out(mat, table, (0, 0, 0))
    for i in range(8):
        t0, t1 = table[i], table[(i + 1) % 8]
        ga, gb, gc = g_hi[(2 * i + 1) % 16], g_hi[(2 * i + 2) % 16], g_hi[(2 * i + 3) % 16]
        m.face_out(mat, [t0, ga, gb], c)
        m.face_out(mat, [t0, gb, t1], c)
        m.face_out(mat, [t1, gb, gc], c)
    for i in range(16):
        m.face_out(mat, [g_hi[i], g_hi[(i + 1) % 16], g_lo[(i + 1) % 16], g_lo[i]], c)
    for i in range(8):
        m0, m1 = mid[i], mid[(i + 1) % 8]
        la, lb, lc = g_lo[(2 * i + 1) % 16], g_lo[(2 * i + 2) % 16], g_lo[(2 * i + 3) % 16]
        m.face_out(mat, [m0, la, lb], c)
        m.face_out(mat, [m0, lb, m1], c)
        m.face_out(mat, [m1, lb, lc], c)
        m.face_out(mat, [m0, m1, (0.0, culet, 0.0)], c)
    m.bottom_pivot()
    return m


def model_crate():
    m = Mesh("crate")
    light = m.material("wood_light", (0.74, 0.52, 0.29), 0.0, 0.75)
    dark = m.material("wood_dark", (0.42, 0.25, 0.12), 0.0, 0.8)
    h, b = 0.5, 0.08  # half size, beam width
    box(m, light, (-0.47, 0.03, -0.47), (0.47, 0.97, 0.47))
    # Vertical corner posts (full height), then horizontal beams between them.
    for sx in (-1, 1):
        for sz in (-1, 1):
            x0, x1 = sorted((sx * h, sx * (h - b)))
            z0, z1 = sorted((sz * h, sz * (h - b)))
            box(m, dark, (x0, 0.0, z0), (x1, 1.0, z1))
    for y0, y1 in ((0.0, b), (1.0 - b, 1.0)):
        for s in (-1, 1):
            z0, z1 = sorted((s * h, s * (h - b)))
            box(m, dark, (-(h - b), y0, z0), (h - b, y1, z1))
            x0, x1 = sorted((s * h, s * (h - b)))
            box(m, dark, (x0, y0, -(h - b)), (x1, y1, h - b))
    # Diagonal braces on the four sides.
    inner = h - b
    span = math.hypot(2 * inner, 2 * (0.5 - b))
    for k, normal in enumerate(((1, 0, 0), (-1, 0, 0), (0, 0, 1), (0, 0, -1))):
        along = (0, 0, 1) if normal[0] else (1, 0, 0)
        sign = 1 if k % 2 == 0 else -1
        d = v_norm(v_add(v_scale(along, sign * 2 * inner), (0, 2 * (0.5 - b), 0)))
        up = v_cross(normal, d)
        center = v_add(v_scale(normal, 0.475), (0, 0.5, 0))
        obox(m, dark, center, (d, up, normal), (span / 2 - 0.02, b / 2 * 0.9, 0.015))
    m.bottom_pivot()
    return m


def model_tree():
    m = Mesh("tree")
    trunk = m.material("bark", (0.42, 0.26, 0.14), 0.0, 0.9)
    leaves = m.material("leaves", (0.25, 0.62, 0.22), 0.0, 0.8)
    leaves_dark = m.material("leaves_dark", (0.16, 0.48, 0.18), 0.0, 0.8)
    lathe(m, trunk, [(0.0, 1.3), (0.11, 1.3), (0.17, 0.0), (0.0, 0.0)], 8, smooth=False)
    tiers = [(0.85, 2.15, 1.05, leaves_dark, 0.0), (1.55, 2.65, 0.82, leaves, 0.35),
             (2.15, 3.05, 0.58, leaves_dark, 0.7)]
    for base, apex, r, mat, rot in tiers:
        profile = [(0.0, apex), (r, base + 0.1), (r * 0.82, base), (0.0, base)]
        lathe(m, mat, profile, 9, smooth=False, angle0=rot)
    m.bottom_pivot()
    return m


def model_rock():
    rng = seeded("rock")
    m = Mesh("rock")
    mat = m.material("rock", (0.46, 0.45, 0.43), 0.0, 0.9)
    verts, faces = icosphere(2)
    waves = [(v_norm((rng.gauss(0, 1), rng.gauss(0, 1), rng.gauss(0, 1))),
              rng.uniform(1.5, 3.5), rng.uniform(0, TAU), rng.uniform(0.04, 0.09))
             for _ in range(7)]
    pts = []
    for v in verts:
        r = 1.0 + sum(amp * math.sin(freq * v_dot(v, d) + ph) for d, freq, ph, amp in waves)
        r += rng.uniform(-0.03, 0.03)
        p = (v[0] * r * 0.56, v[1] * r * 0.45, v[2] * r * 0.5)
        pts.append((p[0], max(p[1], -0.26), p[2]))
    for a, b, c in faces:
        m.face_out(mat, [pts[a], pts[b], pts[c]], (0.0, 0.0, 0.0))
    m.bottom_pivot()
    return m


def model_flag():
    m = Mesh("flag")
    pole = m.material("pole", (0.62, 0.63, 0.66), 0.85, 0.35)
    cloth = m.material("cloth", (0.86, 0.1, 0.08), 0.0, 0.8)
    base = m.material("base", (0.24, 0.24, 0.27), 0.2, 0.6)
    lathe(m, base, [(0.0, 0.07), (0.2, 0.07), (0.25, 0.035), (0.25, 0.0), (0.0, 0.0)], 24)
    lathe(m, pole, [(0.0, 1.98), (0.028, 1.98), (0.028, 0.06), (0.0, 0.06)], 12)
    sphere(m, pole, (0.0, 2.0, 0.0), 0.05, 1)
    # Waving rectangular cloth: a thin closed slab.
    x0, length, y0, y1, half_t = 0.025, 0.72, 1.48, 1.95, 0.008
    nx, ny = 12, 5

    def wave(u):
        return 0.06 * math.sin(math.pi * 1.6 * u) * u

    def slope(u):
        return 0.06 * (math.pi * 1.6 * math.cos(math.pi * 1.6 * u) * u
                       + math.sin(math.pi * 1.6 * u)) / length

    def surf(side):
        grid = []
        for i in range(nx + 1):
            u = i / nx
            n = v_norm((-slope(u) * side, 0.0, side))
            col = []
            for j in range(ny + 1):
                y = y0 + (y1 - y0) * j / ny
                p = (x0 + length * u, y - 0.04 * u, wave(u) + side * half_t)
                col.append(m.vertex(cloth, p, n))
            grid.append(col)
        for i in range(nx):
            for j in range(ny):
                a, b, c, d = grid[i][j], grid[i + 1][j], grid[i][j + 1], grid[i + 1][j + 1]
                m.tri_idx(cloth, a, b, d)
                m.tri_idx(cloth, a, d, c)

    surf(1)
    surf(-1)

    def edge_pt(u, j, side):
        y = y0 + (y1 - y0) * j / ny
        return (x0 + length * u, y - 0.04 * u, wave(u) + side * half_t)

    for i in range(nx):
        u0, u1 = i / nx, (i + 1) / nx
        for j, hint in ((0, (0, -1, 0)), (ny, (0, 1, 0))):
            m.face(cloth, [edge_pt(u0, j, -1), edge_pt(u1, j, -1), edge_pt(u1, j, 1),
                           edge_pt(u0, j, 1)], hint)
    for j in range(ny):
        for u, hint in ((0.0, (-1, 0, 0)), (1.0, (1, 0, 0))):
            m.face(cloth, [edge_pt(u, j, -1), edge_pt(u, j + 1, -1), edge_pt(u, j + 1, 1),
                           edge_pt(u, j, 1)], hint)
    # Pivot: the foot of the pole (already at the origin), not the centre of the bounds.
    return m


def heart_outline(width, fillet):
    """Counter-clockwise heart outline starting at the top notch: a square turned 45
    degrees with semicircles on its two upper sides and a rounded bottom point (smooth
    everywhere except the notch, so the inset bevel rings never cross themselves)."""
    a = width / (1.0 + math.sqrt(0.5))  # square side: width = a / sqrt(2) + a
    k = a / (2.0 * math.sqrt(2.0))
    left_c, right_c, radius = (-k, k), (k, k), a / 2.0
    bottom = (0.0, -a / math.sqrt(2.0))
    out = []

    def arc(c, r, a0, a1, segments, include_end):
        for i in range(segments + (1 if include_end else 0)):
            t = math.radians(a0 + (a1 - a0) * i / segments)
            out.append((c[0] + r * math.cos(t), c[1] + r * math.sin(t)))

    def line(p, q, segments):
        for i in range(segments):
            t = i / segments
            out.append((p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t))

    d = fillet / math.sqrt(2.0)
    p1 = (bottom[0] - d, bottom[1] + d)
    p2 = (bottom[0] + d, bottom[1] + d)
    fc = (bottom[0], bottom[1] + fillet * math.sqrt(2.0))
    arc(left_c, radius, 45.0, 225.0, 26, False)  # notch -> over the left lobe -> L
    line((-2.0 * k, 0.0), p1, 5)
    arc(fc, fillet, 225.0, 315.0, 6, False)
    line(p2, (2.0 * k, 0.0), 5)
    arc(right_c, radius, -45.0, 135.0, 26, False)  # R -> over the right lobe -> notch
    return out


def ear_clip(poly):
    """Triangulates a simple counter-clockwise polygon; returns index triples."""
    idx = list(range(len(poly)))
    tris = []

    def cross(o, a, b):
        return (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])

    def inside(p, a, b, c):
        return cross(a, b, p) >= 0 and cross(b, c, p) >= 0 and cross(c, a, p) >= 0

    guard = 0
    while len(idx) > 3 and guard < 100000:
        guard += 1
        for k in range(len(idx)):
            i0, i1, i2 = idx[k - 1], idx[k], idx[(k + 1) % len(idx)]
            a, b, c = poly[i0], poly[i1], poly[i2]
            if cross(a, b, c) <= 1e-12:
                continue
            if any(inside(poly[j], a, b, c) for j in idx if j not in (i0, i1, i2)):
                continue
            tris.append((i0, i1, i2))
            idx.pop(k)
            break
        else:
            raise RuntimeError("ear clipping failed")
    tris.append(tuple(idx))
    return tris


def model_heart():
    m = Mesh("heart")
    mat = m.material("heart", (0.9, 0.08, 0.14), 0.0, 0.35)
    outline = heart_outline(0.62, 0.075)
    count = len(outline)
    # Outward 2D normals (counter-clockwise polygon: edge normal = (dy, -dx)).
    edge_n = []
    for i in range(count):
        (ax, ay), (bx, by) = outline[i], outline[(i + 1) % count]
        length = math.hypot(bx - ax, by - ay)
        edge_n.append(((by - ay) / length, -(bx - ax) / length))
    vert_n, miter = [], []
    for i in range(count):
        a, b = edge_n[i - 1], edge_n[i]
        n = (a[0] + b[0], a[1] + b[1])
        length = math.hypot(*n)
        n = (n[0] / length, n[1] / length)
        vert_n.append(n)
        miter.append(1.0 / max(0.45, n[0] * b[0] + n[1] * b[1]))
    hz, r, steps = 0.1, 0.045, 5

    def ring_at(phi, side):
        off = r * (1.0 - math.cos(phi))
        z = side * ((hz - r) + r * math.sin(phi))
        pts, nrm = [], []
        for i in range(count):
            nx, ny = vert_n[i]
            px = outline[i][0] - nx * off * miter[i]
            py = outline[i][1] - ny * off * miter[i]
            pts.append((px, py, z))
            nrm.append((nx * math.cos(phi), ny * math.cos(phi), side * math.sin(phi)))
        return pts, nrm

    rings = []
    for k in range(steps, -1, -1):
        rings.append(ring_at(0.5 * math.pi * k / steps, -1))
    for k in range(0, steps + 1):
        rings.append(ring_at(0.5 * math.pi * k / steps, 1))
    ids = [[m.vertex(mat, p, n) for p, n in zip(pts, nrm)] for pts, nrm in rings]
    for a_ring, b_ring in zip(ids, ids[1:]):
        for i in range(count):
            a, b = a_ring[i], a_ring[(i + 1) % count]
            c, d = b_ring[i], b_ring[(i + 1) % count]
            m.tri_idx(mat, a, b, d)
            m.tri_idx(mat, a, d, c)
    for pts, side in ((rings[0][0], -1), (rings[-1][0], 1)):
        cap = [m.vertex(mat, p, (0.0, 0.0, side)) for p in pts]
        for a, b, c in ear_clip([(p[0], p[1]) for p in pts]):
            m.tri_idx(mat, cap[a], cap[b], cap[c])
    m.bottom_pivot()
    return m


def model_key():
    m = Mesh("key")
    gold = m.material(*GOLD)
    # Upright key along X, facing +-Z: ring bow on the left, shaft and teeth to the right.
    torus(m, gold, (-0.19, 0.0, 0.0), 0.085, 0.03, 28, 10)
    torus(m, gold, (-0.075, 0.0, 0.0), 0.036, 0.014, 20, 8)  # collar ring
    shaft = [(0.0, 0.3), (0.022, 0.3), (0.028, 0.294), (0.028, -0.08), (0.0, -0.08)]
    lathe(m, gold, shaft, 14, axis="x")
    box(m, gold, (0.17, -0.105, -0.017), (0.215, -0.02, 0.017))
    box(m, gold, (0.24, -0.08, -0.017), (0.295, -0.02, 0.017))
    m.bottom_pivot()
    return m


def model_spikes():
    m = Mesh("spikes")
    plate = m.material("plate", (0.27, 0.27, 0.3), 0.6, 0.5)
    steel = m.material("spike", (0.8, 0.81, 0.85), 1.0, 0.25)
    k = math.sqrt(2.0)  # a 4-sided lathe turned 45 degrees is a square: radius = half side * k
    lathe(m, plate, [(0.0, 0.1), (0.47 * k, 0.1), (0.5 * k, 0.07), (0.5 * k, 0.0), (0.0, 0.0)],
          4, smooth=False, angle0=math.pi / 4)
    for gx in (-1, 0, 1):
        for gz in (-1, 0, 1):
            c = (gx * 0.32, 0.0, gz * 0.32)
            lathe(m, steel, [(0.0, 0.5), (0.12, 0.1), (0.0, 0.1)], 12, center=c)
    m.bottom_pivot()
    return m


MODELS = {
    "coin.glb": model_coin,
    "gem.glb": model_gem,
    "crate.glb": model_crate,
    "tree.glb": model_tree,
    "rock.glb": model_rock,
    "flag.glb": model_flag,
    "heart.glb": model_heart,
    "key.glb": model_key,
    "spikes.glb": model_spikes,
}


def box_uv(p, n):
    """Box projection in metres: the dominant normal axis picks the plane."""
    ax = max(range(3), key=lambda k: abs(n[k]))
    if ax == 0:
        return (p[2] * (1 if n[0] < 0 else -1), -p[1])
    if ax == 1:
        return (p[0], p[2] * (1 if n[1] > 0 else -1))
    return (p[0] * (1 if n[2] > 0 else -1), -p[1])


def r4(v):
    return round(v, 4)


def glb_bytes(mesh):
    """Serialises a Mesh as glTF 2.0 binary (one node, one mesh, a primitive per material)."""
    binary = bytearray()
    views, accessors, primitives = [], [], []

    def add_view(data, target):
        while len(binary) % 4:
            binary.append(0)
        views.append({"buffer": 0, "byteOffset": len(binary), "byteLength": len(data),
                      "target": target})
        binary.extend(data)
        return len(views) - 1

    for mat, prim in enumerate(mesh.prims):
        if not prim["idx"]:
            continue
        pos32 = [struct.unpack("<3f", struct.pack("<3f", *p)) for p in prim["pos"]]
        nrm = prim["nrm"]
        uvs = [box_uv(p, n) for p, n in zip(prim["pos"], nrm)]
        count = len(pos32)
        attrs = {}
        data = b"".join(struct.pack("<3f", *p) for p in pos32)
        view = add_view(data, 34962)
        accessors.append({"bufferView": view, "componentType": 5126, "count": count,
                          "type": "VEC3",
                          "min": [min(p[k] for p in pos32) for k in range(3)],
                          "max": [max(p[k] for p in pos32) for k in range(3)]})
        attrs["POSITION"] = len(accessors) - 1
        view = add_view(b"".join(struct.pack("<3f", *n) for n in nrm), 34962)
        accessors.append({"bufferView": view, "componentType": 5126, "count": count,
                          "type": "VEC3"})
        attrs["NORMAL"] = len(accessors) - 1
        view = add_view(b"".join(struct.pack("<2f", *uv) for uv in uvs), 34962)
        accessors.append({"bufferView": view, "componentType": 5126, "count": count,
                          "type": "VEC2"})
        attrs["TEXCOORD_0"] = len(accessors) - 1
        if count < 65536:
            data, ctype = struct.pack(f"<{len(prim['idx'])}H", *prim["idx"]), 5123
        else:
            data, ctype = struct.pack(f"<{len(prim['idx'])}I", *prim["idx"]), 5125
        view = add_view(data, 34963)
        accessors.append({"bufferView": view, "componentType": ctype,
                          "count": len(prim["idx"]), "type": "SCALAR"})
        primitives.append({"attributes": attrs, "indices": len(accessors) - 1,
                           "material": mat, "mode": 4})
    while len(binary) % 4:
        binary.append(0)
    materials = []
    for name, rgb, metallic, roughness, emissive in mesh.materials:
        entry = {"name": name, "pbrMetallicRoughness": {
            "baseColorFactor": [r4(c) for c in rgb] + [1.0],
            "metallicFactor": r4(metallic), "roughnessFactor": r4(roughness)}}
        if emissive:
            entry["emissiveFactor"] = [r4(c) for c in emissive]
        materials.append(entry)
    doc = {
        "asset": {"version": "2.0",
                  "generator": "Ember tools/make_starter_content.py (CC0 1.0)"},
        "scene": 0,
        "scenes": [{"name": mesh.name, "nodes": [0]}],
        "nodes": [{"name": mesh.name, "mesh": 0}],
        "meshes": [{"name": mesh.name, "primitives": primitives}],
        "materials": materials,
        "accessors": accessors,
        "bufferViews": views,
        "buffers": [{"byteLength": len(binary)}],
    }
    js = json.dumps(doc, separators=(",", ":")).encode("utf-8")
    while len(js) % 4:
        js += b" "
    total = 12 + 8 + len(js) + 8 + len(binary)
    return (struct.pack("<4sII", b"glTF", 2, total)
            + struct.pack("<I4s", len(js), b"JSON") + js
            + struct.pack("<I4s", len(binary), b"BIN\x00") + bytes(binary))


# ---------------------------------------------------------------------------
# Validation of the written files
# ---------------------------------------------------------------------------


class Problems:
    def __init__(self):
        self.items = []

    def check(self, ok, what):
        if not ok:
            self.items.append(what)


def read_glb(data):
    magic, version, total = struct.unpack_from("<4sII", data, 0)
    assert magic == b"glTF" and version == 2 and total == len(data), "bad glb header"
    jlen, jtype = struct.unpack_from("<I4s", data, 12)
    assert jtype == b"JSON" and jlen % 4 == 0
    doc = json.loads(data[20:20 + jlen])
    blen, btype = struct.unpack_from("<I4s", data, 20 + jlen)
    assert btype == b"BIN\x00" and blen % 4 == 0
    binary = data[28 + jlen:28 + jlen + blen]
    assert 28 + jlen + blen == len(data)
    assert doc["buffers"][0]["byteLength"] == blen
    return doc, binary


def read_accessor(doc, binary, index):
    acc = doc["accessors"][index]
    view = doc["bufferViews"][acc["bufferView"]]
    comps = {"SCALAR": 1, "VEC2": 2, "VEC3": 3}[acc["type"]]
    fmt_char = {5126: "f", 5123: "H", 5125: "I"}[acc["componentType"]]
    size = struct.calcsize(fmt_char) * comps
    assert view["byteOffset"] % 4 == 0
    assert acc["count"] * size <= view["byteLength"]
    assert view["byteOffset"] + view["byteLength"] <= len(binary)
    vals = struct.unpack_from(f"<{acc['count'] * comps}{fmt_char}", binary, view["byteOffset"])
    if comps == 1:
        return list(vals), acc, view
    return [vals[i:i + comps] for i in range(0, len(vals), comps)], acc, view


def validate_glb(name, data, problems):
    """Structural and geometric checks of a written glb; returns per-primitive geometry."""
    doc, binary = read_glb(data)
    out = []
    problems.check(len(doc["nodes"]) == 1 and doc["nodes"][0]["name"] == name[:-4],
                   f"{name}: expected one root node named after the model")
    for p_i, prim in enumerate(doc["meshes"][0]["primitives"]):
        tag = f"{name} primitive {p_i}"
        pos, pacc, pview = read_accessor(doc, binary, prim["attributes"]["POSITION"])
        nrm, nacc, _ = read_accessor(doc, binary, prim["attributes"]["NORMAL"])
        uv, uacc, _ = read_accessor(doc, binary, prim["attributes"]["TEXCOORD_0"])
        idx, iacc, iview = read_accessor(doc, binary, prim["indices"])
        problems.check(pview["target"] == 34962 and iview["target"] == 34963,
                       f"{tag}: buffer view targets")
        problems.check(len(pos) == len(nrm) == len(uv), f"{tag}: attribute counts differ")
        problems.check(len(idx) % 3 == 0 and idx, f"{tag}: index count")
        problems.check(all(0 <= i < len(pos) for i in idx), f"{tag}: index out of range")
        for k in range(3):
            problems.check(pacc["min"][k] == min(p[k] for p in pos)
                           and pacc["max"][k] == max(p[k] for p in pos), f"{tag}: min/max")
        problems.check(all(abs(v_len(n) - 1.0) < 1e-3 for n in nrm), f"{tag}: normal length")
        problems.check(all(math.isfinite(c) for p in pos + nrm + uv for c in p),
                       f"{tag}: non-finite data")
        bad_winding, volume = 0, 0.0
        edges = {}

        def key(p):
            return tuple(round(c, 5) for c in p)

        for t in range(0, len(idx), 3):
            a, b, c = idx[t], idx[t + 1], idx[t + 2]
            pa, pb, pc = pos[a], pos[b], pos[c]
            cross = v_cross(v_sub(pb, pa), v_sub(pc, pa))
            nsum = v_add(v_add(nrm[a], nrm[b]), nrm[c])
            if v_dot(cross, nsum) <= 0:
                bad_winding += 1
            volume += v_dot(pa, v_cross(pb, pc)) / 6.0
            ka, kb, kc = key(pa), key(pb), key(pc)
            for e in ((ka, kb), (kb, kc), (kc, ka)):
                edges[e] = edges.get(e, 0) + 1
        open_edges = sum(1 for (u, w), cnt in edges.items() if edges.get((w, u), 0) != cnt)
        problems.check(bad_winding == 0, f"{tag}: {bad_winding} triangles wound against normals")
        problems.check(open_edges == 0, f"{tag}: {open_edges} unmatched edges (not watertight)")
        problems.check(volume > 0, f"{tag}: signed volume {volume:.5f} (inside out)")
        out.append((pos, idx, doc["materials"][prim["material"]]))
    return doc, out


def validate_wav(path, sr_expected, peak_db, loop, problems, max_bytes):
    name = os.path.basename(path)
    with wave.open(path, "rb") as w:
        problems.check(w.getnchannels() == 1 and w.getsampwidth() == 2
                       and w.getframerate() == sr_expected, f"{name}: format")
        frames = w.readframes(w.getnframes())
    x = [v / 32767.0 for v in struct.unpack(f"<{len(frames) // 2}h", frames)]
    peak = max(abs(v) for v in x)
    problems.check(abs(20 * math.log10(peak) - peak_db) < 0.2, f"{name}: peak {peak:.3f}")
    problems.check(abs(sum(x) / len(x)) < 2e-3, f"{name}: DC offset {sum(x) / len(x):.5f}")
    problems.check(os.path.getsize(path) <= max_bytes, f"{name}: too large")
    if loop:
        typical = sorted(abs(x[i + 1] - x[i]) for i in range(len(x) - 1))
        p99 = typical[int(len(typical) * 0.99)]
        seam = abs(x[0] - x[-1])
        problems.check(seam <= p99, f"{name}: loop seam jump {seam:.4f} > p99 step {p99:.4f}")
    else:
        problems.check(abs(x[0]) < 0.01 and abs(x[-1]) < 0.002, f"{name}: hard edges")
    return x


def read_png_rows(path, problems):
    """The RGB pixel rows of a PNG this script wrote."""
    name = os.path.basename(path)
    with open(path, "rb") as f:
        data = f.read()
    problems.check(data[:8] == b"\x89PNG\r\n\x1a\n", f"{name}: signature")
    width, height = struct.unpack(">II", data[16:24])
    idat = b""
    pos = 8
    while pos < len(data):
        length, kind = struct.unpack(">I4s", data[pos:pos + 8])
        if kind == b"IDAT":
            idat += data[pos + 8:pos + 8 + length]
        pos += 12 + length
    return unfilter_rows(zlib.decompress(idat), width, height)


def validate_png(path, problems):
    name = os.path.basename(path)
    rows = read_png_rows(path, problems)
    # Seamless tiling: the texture is symmetric about its borders, so the first and last
    # columns/rows must mirror each other.
    problems.check(rows[0] == rows[-1], f"{name}: top/bottom rows do not tile")
    problems.check(all(r[0:3] == r[-3:] for r in rows), f"{name}: left/right columns do not tile")


def validate_periodic_png(path, problems):
    """Seamless tiling of a texture that repeats (rather than mirrors): stepping across the
    seam (last row to first, last column to first) changes about as much as the largest
    step between neighbouring rows or columns inside the texture, not more (a seam shows
    as a jump bigger than anything inside)."""
    name = os.path.basename(path)
    rows = read_png_rows(path, problems)
    size = len(rows)
    problems.check(size == PBR_SIZE and len(rows[0]) == PBR_SIZE * 3, f"{name}: size")

    def step(a, b):
        return sum(abs(x - y) for x, y in zip(a, b)) / len(a)

    cols = [bytes(r[x * 3 + k] for r in rows for k in range(3)) for x in range(size)]
    for what, lines in (("rows", rows), ("columns", cols)):
        inside = max(step(lines[i], lines[i + 1]) for i in range(size - 1))
        seam = step(lines[-1], lines[0])
        problems.check(seam <= inside * 1.1, f"{name}: {what} seam step {seam:.1f} > {inside:.1f}")


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

LICENSE = """Ember Starter Content
=====================

Every file in this folder (sounds, music, models, textures and materials) is
generated from code by tools/make_starter_content.py (the character model by
tools/make_character.py) in the Ember repository, using only the Python
standard library: no recorded, downloaded or third-party material is included.
Re-run those scripts to regenerate the files byte for byte.

To the extent possible under law, the authors have dedicated all copyright and
related and neighbouring rights to these files to the public domain worldwide,
under the CC0 1.0 Universal Public Domain Dedication:
https://creativecommons.org/publicdomain/zero/1.0/

You may use, modify and distribute them, in commercial games too, without
asking permission and without attribution.
"""


def write_text(path, text):
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)


def main():
    dirs = {k: os.path.join(OUT, k) for k in ("sounds", "music", "models", "textures",
                                               "materials")}
    for d in dirs.values():
        os.makedirs(d, exist_ok=True)
    problems = Problems()

    for name, make in SOUNDS.items():
        path = os.path.join(dirs["sounds"], name)
        write_wav(path, make(), SFX_RATE)
        validate_wav(path, SFX_RATE, -3.0, False, problems, 120_000)
    for name, make in MUSIC.items():
        path = os.path.join(dirs["music"], name)
        write_wav(path, make(), MUSIC_RATE)
        validate_wav(path, MUSIC_RATE, -6.0, True, problems, 750_000)
    for name, colors in GRIDS.items():
        path = os.path.join(dirs["textures"], name)
        write_png(path, TEX_SIZE, TEX_SIZE, grid_pixels(*colors))
        validate_png(path, problems)
    for surface, make in SURFACES.items():
        for name, rows in surface_textures(surface, make, PBR_SIZE).items():
            path = os.path.join(dirs["textures"], name)
            write_png(path, PBR_SIZE, PBR_SIZE, rows)
            validate_periodic_png(path, problems)
    for name, text in MATERIALS.items():
        write_text(os.path.join(dirs["materials"], name), text)
        for line in text.splitlines():
            if "_texture" in line:
                tex = line.split('"')[1]
                rel = tex[len(PROJECT_PREFIX) + 1:]
                problems.check(tex.startswith(PROJECT_PREFIX + "/")
                               and os.path.exists(os.path.join(OUT, rel)),
                               f"{name}: texture {tex} missing")
    for name, make in MODELS.items():
        data = glb_bytes(make())
        path = os.path.join(dirs["models"], name)
        with open(path, "wb") as f:
            f.write(data)
        validate_glb(name, data, problems)
        problems.check(len(data) < 100_000, f"{name}: {len(data)} bytes")
    write_text(os.path.join(OUT, "LICENSE.txt"), LICENSE)

    total = 0
    for base, _, files in sorted(os.walk(OUT)):
        for f in sorted(files):
            total += os.path.getsize(os.path.join(base, f))
    # The editor binary embeds all of it; the PBR textures are most of it.
    problems.check(total < 11_000_000, f"content/starter is {total} bytes")
    if problems.items:
        for p in problems.items:
            sys.stderr.write(f"error: {p}\n")
        sys.exit(1)
    rel = os.path.relpath(OUT, ROOT)
    sys.stdout.write(f"wrote {rel} ({total / 1e6:.2f} MB), all checks passed\n")


if __name__ == "__main__":
    main()
