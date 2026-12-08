#!/usr/bin/env python3
"""Benchmark: anything vs Everything (es.exe) vs rg.

Method (Mytkowicz-aware):
  - cells (workload x tool) run interleaved in randomized order each round
  - one warmup round, then REPS measured rounds
  - wall time per process invocation (honest CLI-to-CLI comparison:
    es and anything both pay process spawn + daemon IPC, rg is standalone)
  - anything's engine query_ms parsed from stderr as a secondary metric
  - report median [p10, p90], never a single best time

Usage: python bench/bench.py [--reps N] [--workload name] [--include-slow] [--volume VOL]
"""

import argparse
import json
import os
import random
import re
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
ANY = os.environ.get("ANYTHING_BIN") or shutil.which("anything") or shutil.which("anything.exe")
RG = shutil.which("rg") or shutil.which("rg.exe")
ES = shutil.which("es") or shutil.which("es.exe")

BIG = ["--max-results", "2000000", "--max-bytes", "300000000"]
WIN_ROOT = os.environ.get("SYSTEMROOT") or r"C:\Windows"
WIN_ROOT_FS = WIN_ROOT.replace("\\", "/")
ES_REPO = ["-path", str(REPO), "-a-d"]
ES_WIN = ["-path", WIN_ROOT, "-a-d"]

# needle must be rare-but-present on both indexes
NEEDLE = "costprobe"
WIN_NEEDLE = "notepad.exe"


def resolve_volume(cli_vol):
    raw = (cli_vol or os.environ.get("ANYTHING_BENCH_VOL") or REPO.drive or "C:").strip()
    raw = raw.rstrip("\\/")
    if len(raw) == 1 and raw.isalpha():
        raw += ":"
    return raw


def build_workloads(vol):
    vol_bs = f"{vol}\\"
    vol_fs = f"{vol}/"
    es_vol = ["-path", vol_bs, "-a-d"]
    repo_str = str(REPO)
    return {
        # ignore-respecting enumeration of the repo — the agent workload
        "repo-files-ign": {
            "anything": [ANY, "rg", "--files", "."] + BIG if ANY else None,
            "rg": [RG, "--files"] if RG else None,
            "everything": None,  # no ignore semantics exist in Everything
            "cwd": repo_str,
            "available": REPO.exists(),
        },
        # raw enumeration of everything under the repo (incl. target/, .git/)
        "repo-files-raw": {
            "anything": [ANY, "find", ".", "-type", "f"] + BIG if ANY else None,
            "rg": [RG, "--files", "--hidden", "--no-ignore"] if RG else None,
            "everything": [ES] + ES_REPO + ["*"] if ES else None,
            "cwd": repo_str,
            "available": REPO.exists(),
        },
        # rare needle inside the repo subtree
        "repo-name": {
            "anything": [ANY, "rg", "--files", ".", "-g", f"*{NEEDLE}*"] + BIG if ANY else None,
            "rg": [RG, "--files", "-g", f"*{NEEDLE}*"] if RG else None,
            "everything": [ES] + ES_REPO + [NEEDLE] if ES else None,
            "cwd": repo_str,
            "available": REPO.exists(),
        },
        # glob under repo
        "repo-glob-rs": {
            "anything": [ANY, "rg", "--files", ".", "-g", "*.rs"] + BIG if ANY else None,
            "rg": [RG, "--files", "-g", "*.rs"] if RG else None,
            "everything": [ES] + ES_REPO + ["*.rs"] if ES else None,
            "cwd": repo_str,
            "available": REPO.exists(),
        },
        # rare needle in Windows system directory (large tree, cross-volume)
        "win-name": {
            "anything": [ANY, "find", WIN_ROOT_FS, "-type", "f", "-iname", f"*{WIN_NEEDLE}*"] + BIG if ANY else None,
            "rg": [RG, "--files", WIN_ROOT_FS, "-g", f"*{WIN_NEEDLE}*"] if RG else None,
            "everything": [ES] + ES_WIN + [WIN_NEEDLE] if ES else None,
            "cwd": repo_str,
            "available": Path(WIN_ROOT_FS).exists(),
        },
        # raw enumeration of Windows system directory — large-tree walk
        "win-files-raw": {
            "anything": [ANY, "find", WIN_ROOT_FS, "-type", "f"] + BIG if ANY else None,
            "rg": [RG, "--files", "--hidden", "--no-ignore", WIN_ROOT_FS] if RG else None,
            "everything": [ES] + ES_WIN + ["*"] if ES else None,
            "cwd": repo_str,
            "slow": True,  # rg walks ~hundreds of thousands of files
            "available": Path(WIN_ROOT_FS).exists(),
        },
        # rare needle across the target volume — the classic Everything use case
        "vol-name": {
            "anything": [ANY, "find", vol_fs, "-type", "f", "-iname", f"*{NEEDLE}*"] + BIG if ANY else None,
            "rg": [RG, "--files", "--hidden", vol_fs, "-g", f"*{NEEDLE}*"] if RG else None,
            "everything": [ES] + es_vol + [NEEDLE] if ES else None,
            "cwd": repo_str,
            "slow": True,  # rg walks the entire volume
            "available": Path(vol_fs).exists(),
        },
        # floor probes: query matching nothing — isolates spawn+IPC overhead
        "floor-empty": {
            "anything": [ANY, "find", ".", "-type", "f", "-iname", "*zzzzn0suchth1ng*"] + BIG if ANY else None,
            "rg": [RG, "--files", "-g", "*zzzzn0suchth1ng*"] if RG else None,
            "everything": [ES, "zzzzn0suchth1ng"] if ES else None,
            "cwd": repo_str,
            "available": REPO.exists(),
        },
    }


QMS_RE = re.compile(r"query_ms=([0-9.]+)")


def run_cell(cmd, cwd):
    t0 = time.perf_counter()
    try:
        p = subprocess.run(cmd, cwd=cwd, capture_output=True, timeout=280)
        wall_ms = (time.perf_counter() - t0) * 1000
        lines = p.stdout.count(b"\n")
        qms = None
        m = QMS_RE.search(p.stderr.decode(errors="replace"))
        if m:
            qms = float(m.group(1))
        return {"wall_ms": wall_ms, "lines": lines, "query_ms": qms, "timeout": False}
    except subprocess.TimeoutExpired:
        wall_ms = (time.perf_counter() - t0) * 1000
        return {"wall_ms": wall_ms, "lines": 0, "query_ms": None, "timeout": True}


def pct(xs, q):
    xs = sorted(xs)
    i = min(len(xs) - 1, max(0, round(q * (len(xs) - 1))))
    return xs[i]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--reps", type=int, default=15)
    ap.add_argument("--workload", default=None)
    ap.add_argument("--include-slow", action="store_true")
    ap.add_argument("--volume", default=None, help="Target volume (env: ANYTHING_BENCH_VOL; default: repo drive or C:)")
    ap.add_argument("--out", default=None)
    args = ap.parse_args()

    vol = resolve_volume(args.volume)
    workloads = build_workloads(vol)

    missing_tools = [name for name, path in (("anything", ANY), ("rg", RG), ("everything", ES)) if not path]
    if missing_tools:
        print(f"note: skipping unavailable tools: {', '.join(missing_tools)}", file=sys.stderr)

    names = [n for n in workloads if args.workload in (None, n)]
    cells = []
    for w in names:
        spec = workloads[w]
        if spec.get("slow") and not args.include_slow:
            continue
        if not spec.get("available", True):
            print(f"note: skipping unavailable workload: {w}", file=sys.stderr)
            continue
        for tool in ("anything", "rg", "everything"):
            cmd = spec[tool]
            if cmd:
                cells.append({"workload": w, "tool": tool, "cmd": cmd, "cwd": spec["cwd"]})

    if not cells:
        print("no runnable benchmark cells (tools or target volumes unavailable)", file=sys.stderr)
        if args.out:
            Path(args.out).write_text("{}\n", encoding="utf-8")
        return

    rng = random.Random(20260314)
    results = {(c["workload"], c["tool"]): [] for c in cells}

    def one_round(pool):
        order = pool[:]
        rng.shuffle(order)
        for c in order:
            r = run_cell(c["cmd"], c["cwd"])
            results[(c["workload"], c["tool"])].append(r)

    slow_keys = {(c["workload"], c["tool"]) for c in cells if workloads[c["workload"]].get("slow")}
    fast = [c for c in cells if (c["workload"], c["tool"]) not in slow_keys]
    slow = [c for c in cells if (c["workload"], c["tool"]) in slow_keys]

    if fast:
        one_round(fast)  # warmup — populate OS/daemon caches, unmeasured
        for k in [(c["workload"], c["tool"]) for c in fast]:
            results[k].clear()
        for _ in range(args.reps):
            one_round(fast)

    if slow:
        slow_reps = 2
        one_round(slow)  # warmup — critical for rg volume walks (OS cache)
        for k in [(c["workload"], c["tool"]) for c in slow]:
            results[k].clear()
        for _ in range(slow_reps):
            one_round(slow)

    table = {}
    for (w, tool), rs in results.items():
        walls = [r["wall_ms"] for r in rs]
        qms = [r["query_ms"] for r in rs if r["query_ms"] is not None]
        table.setdefault(w, {})[tool] = {
            "med": statistics.median(walls),
            "p10": pct(walls, 0.1),
            "p90": pct(walls, 0.9),
            "lines": statistics.median(r["lines"] for r in rs),
            "timeouts": sum(1 for r in rs if r["timeout"]),
            "qmed": statistics.median(qms) if qms else None,
        }

    print(f"\n{'workload':<16}{'tool':<12}{'wall med ms':>12}{'[p10,p90]':>18}{'eng ms':>9}{'lines':>8}")
    print("-" * 76)
    for w in names:
        if w not in table:
            continue
        row = table[w]
        for tool in ("anything", "rg", "everything"):
            if tool not in row:
                continue
            t = row[tool]
            q = f"{t['qmed']:.2f}" if t["qmed"] is not None else "-"
            to = " TIMEOUT" if t["timeouts"] else ""
            print(f"{w:<16}{tool:<12}{t['med']:>11.1f}  [{t['p10']:.1f},{t['p90']:.1f}]{q:>9}{int(t['lines']):>8}{to}")
        if "anything" in row:
            base = row["anything"]["med"]
            for tool in ("rg", "everything"):
                if tool in row and base > 0:
                    ratio = row[tool]["med"] / base
                    print(f"{'  ratio':<16}{tool + '/any':<12}{ratio:>11.1f}x")
        print()

    if args.out:
        Path(args.out).write_text(json.dumps(table, indent=2), encoding="utf-8")


if __name__ == "__main__":
    main()
