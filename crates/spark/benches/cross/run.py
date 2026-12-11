#!/usr/bin/env python3
"""Cross-language benchmark: the same programs in Spark, Lua, LuaJIT,
Python, Node and C, timed as whole processes. `spark` is the interpreter
with its JIT; `spark aot` runs the same program on ahead-of-time C
(docs/spark/aot.md), built once per program before timing.

Every program in programs/ prints one checksum line; all languages must
agree on it. Each (program, language) pair runs 5 times, interleaved so
every language sees the same background load, pinned to one core by
`measure` (measure.c), which records wall time, CPU time and peak RSS.
The table reports the median CPU time and median peak RSS.

    python3 crates/spark/benches/cross/run.py [program ...]

Languages are found on PATH or through environment variables; missing
ones are skipped:

    LUA=lua5.4  LUAJIT=luajit  PYTHON=python3  NODE=node  CC=cc
    LUA_SRC=<lua-5.4 src dir with lua.h and liblua.a>
    LUAJIT_SRC=<LuaJIT src dir with lua.h and libluajit.a>
        (the host-call benchmark embeds Lua through luahost.c)
    BENCH_CPU=3  (the core to pin to)

Build products and results.json go to target/spark-cross/.
"""

import json
import os
import shutil
import statistics
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
PROGRAMS = os.path.join(HERE, "programs")
OUT = os.path.join(os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target")), "spark-cross")
BENCHES = ["startup", "fib", "mandel", "nbody", "sieve", "particles", "alloc", "map", "strings", "hostcall",
           "calls", "sort", "matmul", "vecmath"]
CPU = os.environ.get("BENCH_CPU", "3")
RUNS = 5


def tool(var, *names):
    for name in (os.environ.get(var),) + names:
        if name and shutil.which(name):
            return shutil.which(name)
    return None


def sh(argv):
    subprocess.run(argv, check=True)


def build():
    os.makedirs(OUT, exist_ok=True)
    cc = tool("CC", "cc", "gcc", "clang")
    if not cc:
        sys.exit("a C compiler is needed for the measuring tool (set CC)")
    measure = os.path.join(OUT, "measure")
    try:
        sh([cc, "-O2", "-static", os.path.join(HERE, "measure.c"), "-o", measure])
    except subprocess.CalledProcessError:
        sh([cc, "-O2", os.path.join(HERE, "measure.c"), "-o", measure])
    sh(["cargo", "build", "--release", "-q", "-p", "spark-lang", "--example", "sparkrun"])
    target = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target"))
    langs = {"spark": [os.path.join(target, "release", "examples", "sparkrun")], "_ext": {"spark": ".spk"}}
    for name, var, cands in [("lua5.4", "LUA", ("lua5.4", "lua")), ("luajit", "LUAJIT", ("luajit",)),
                             ("python3", "PYTHON", ("python3",)), ("node", "NODE", ("node",))]:
        exe = tool(var, *cands)
        if exe:
            ext = {"lua5.4": ".lua", "luajit": ".lua", "python3": ".py", "node": ".js"}[name]
            langs[name] = [exe]
            langs["_ext"][name] = ext
            if name == "luajit":
                langs["luajit -joff"] = [exe, "-joff"]
                langs["_ext"]["luajit -joff"] = ".lua"
            if name == "node":
                langs["node --jitless"] = [exe, "--jitless"]
                langs["_ext"]["node --jitless"] = ".js"
    # Ahead-of-time libraries (skipped where the build cannot make them).
    aot = {}
    for b in BENCHES:
        prog = os.path.join(PROGRAMS, b + ".spk")
        if not os.path.exists(prog):
            continue
        lib = os.path.join(OUT, b + ".aot.so")
        env = dict(os.environ, SPARK_AOT_BUILD=lib)
        p = subprocess.run(langs["spark"] + [prog], env=env, capture_output=True, text=True)
        if p.returncode == 0 and os.path.exists(lib):
            aot[b] = lib
        else:
            print(f"{b}: no ahead-of-time library ({p.stderr.strip()[:200]})", flush=True)
    if aot:
        langs["spark aot"] = aot
    cbins = {}
    for b in BENCHES:
        src = os.path.join(PROGRAMS, b + ".c")
        if os.path.exists(src):
            exe = os.path.join(OUT, b + ".cbin")
            sh([cc, "-O2", src, "-o", exe, "-lm"])
            cbins[b] = exe
    hosts = {}
    for name, var, lib in [("lua5.4", "LUA_SRC", "lua"), ("luajit", "LUAJIT_SRC", "luajit")]:
        src = os.environ.get(var)
        if src and name in langs:
            exe = os.path.join(OUT, "luahost-" + lib)
            sh([cc, "-O2", os.path.join(HERE, "luahost.c"), "-I", src, "-L", src,
                "-o", exe, "-l:lib" + lib + ".a", "-lm", "-ldl"])
            hosts[name] = exe
            if name == "luajit":
                hosts["luajit -joff"] = exe
    return measure, langs, cbins, hosts


def command(b, lang, langs, cbins, hosts):
    if lang == "C -O2":
        return [cbins[b]] if b in cbins else None
    if lang == "spark aot":
        lib = langs["spark aot"].get(b)
        prog = os.path.join(PROGRAMS, b + ".spk")
        return ["env", "SPARK_AOT_LIB=" + lib] + langs["spark"] + [prog] if lib else None
    prog = os.path.join(PROGRAMS, b + langs["_ext"][lang])
    if b == "hostcall":
        if lang == "spark":
            return langs["spark"] + [prog]
        if lang in hosts:
            if lang == "luajit -joff":
                prog = os.path.join(PROGRAMS, "hostcall_joff.lua")
            return [hosts[lang], prog]
        return None
    return langs[lang] + [prog] if os.path.exists(prog) else None


def run_once(measure, argv):
    result = os.path.join(OUT, "m.txt")
    p = subprocess.run([measure, result, CPU] + argv, capture_output=True, text=True)
    wall, cpu, rss, status = open(result).read().split()
    lines = p.stdout.strip().splitlines()
    return {"wall": float(wall), "cpu": float(cpu), "rss_kb": int(rss), "ok": status == "0",
            "out": lines[-1] if lines else "", "err": p.stderr}


def main():
    measure, langs, cbins, hosts = build()
    order = [l for l in ["spark", "spark aot", "lua5.4", "luajit -joff", "luajit", "python3", "node --jitless", "node"] if l in langs]
    order.append("C -O2")
    results = {}
    for b in sys.argv[1:] or BENCHES:
        argvs = {l: command(b, l, langs, cbins, hosts) for l in order}
        argvs = {l: a for l, a in argvs.items() if a}
        runs = {l: [] for l in argvs}
        for _ in range(RUNS):
            for l, argv in argvs.items():
                if runs[l] is None:
                    continue
                r = run_once(measure, argv)
                if not r["ok"]:
                    print(f"{b} {l} FAILED: {r['err'][:300]}", flush=True)
                    runs[l] = None
                    continue
                runs[l].append(r)
        results[b] = {}
        expected = None
        for l in argvs:
            rs = runs[l]
            if not rs:
                continue
            out = rs[0]["out"]
            expected = expected or out
            m = {"cpu": statistics.median(r["cpu"] for r in rs),
                 "wall": statistics.median(r["wall"] for r in rs),
                 "rss_mb": statistics.median(r["rss_kb"] for r in rs) / 1024,
                 "out": out, "match": out == expected}
            results[b][l] = m
            flag = "" if m["match"] else f"  CHECKSUM MISMATCH {out} != {expected}"
            print(f"{b:10} {l:15} cpu {m['cpu']:7.3f} s  rss {m['rss_mb']:7.1f} MB{flag}", flush=True)
    with open(os.path.join(OUT, "results.json"), "w") as f:
        json.dump(results, f, indent=1)
    print("\n| program | " + " | ".join(order) + " |")
    print("|---|" + "---|" * len(order))
    for b, row in results.items():
        cells = [f"{row[l]['cpu']:.3f} s / {row[l]['rss_mb']:.1f} MB" if l in row else "—" for l in order]
        print(f"| {b} | " + " | ".join(cells) + " |")


main()
