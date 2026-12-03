import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

def synthetic_name(index):
    if index % 97 < 3:
        return f"needle_{index:06}.txt"
    return f"file_{index:06}.dat"

def generate_tree(root, files, fanout):
    marker = root / ".anything-benchmark-tree"
    if root.exists():
        if not marker.exists():
            raise RuntimeError(f"refusing to replace unmarked directory: {root}")
        shutil.rmtree(root)
    root.mkdir(parents=True)
    marker.write_text("generated deterministic benchmark tree\n", encoding="utf-8")
    payload = b"anything deterministic benchmark\n"
    for index in range(files):
        directory = root / f"dir_{index // fanout:04}"
        directory.mkdir(parents=True, exist_ok=True)
        (directory / synthetic_name(index)).write_bytes(payload + str(index).encode("ascii") + b"\n")

def percentile(values, pct):
    if not values:
        return None
    ordered = sorted(values)
    rank = (len(ordered) * pct + 99) // 100 - 1
    return ordered[max(0, min(rank, len(ordered) - 1))]

def stats(samples, count):
    return {
        "status": "ok",
        "iterations": len(samples),
        "ms_min": min(samples),
        "ms_p50": percentile(samples, 50),
        "ms_p99": percentile(samples, 99),
        "ms_max": max(samples),
        "matches": count,
    }

def walkdir_benchmark(root, needle, iterations):
    folded = needle.casefold()
    samples = []
    count = 0
    for _ in range(iterations):
        started = time.perf_counter_ns()
        count = 0
        for base, dirs, files in os.walk(root):
            for name in dirs + files:
                if folded in name.casefold():
                    count += 1
        samples.append((time.perf_counter_ns() - started) / 1_000_000)
    result = stats(samples, count)
    result["measurement"] = "cold recursive filesystem traversal per iteration using Python os.walk"
    return result

def subprocess_benchmark(command, iterations, measurement):
    samples = []
    count = 0
    for _ in range(iterations):
        started = time.perf_counter_ns()
        proc = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, errors="replace")
        samples.append((time.perf_counter_ns() - started) / 1_000_000)
        if proc.returncode not in (0, 1):
            return {"status": "error", "stderr": proc.stderr.strip(), "returncode": proc.returncode}
        count = len([line for line in proc.stdout.splitlines() if line.strip()])
    result = stats(samples, count)
    result["measurement"] = measurement
    return result

def anything_benchmark(executable, files, fanout, needle, iterations):
    command = [
        executable,
        "bench-index",
        "--files",
        str(files),
        "--fanout",
        str(fanout),
        "--needle",
        needle,
        "--iterations",
        str(iterations),
    ]
    started = time.perf_counter_ns()
    proc = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, errors="replace")
    wall_ms = (time.perf_counter_ns() - started) / 1_000_000
    if proc.returncode != 0:
        return {"status": "error", "stderr": proc.stderr.strip(), "returncode": proc.returncode}
    try:
        payload = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        return {"status": "error", "stderr": f"invalid JSON from anything bench-index: {exc}"}
    payload["status"] = "ok"
    payload["process_wall_ms"] = wall_ms
    payload["measurement"] = "warm synthetic in-memory index query timings reported by anything bench-index; process wall time includes index construction"
    return payload

def default_anything():
    candidates = [
        Path("target") / "release" / "anything.exe",
        Path("target") / "debug" / "anything.exe",
    ]
    for candidate in candidates:
        if candidate.exists():
            return str(candidate)
    return shutil.which("anything")

def main():
    parser = argparse.ArgumentParser(description="Deterministic generated-tree benchmark for anything and available filesystem search baselines.")
    parser.add_argument("--files", type=int, default=20000)
    parser.add_argument("--fanout", type=int, default=100)
    parser.add_argument("--needle", default="needle")
    parser.add_argument("--iterations", type=int, default=30)
    parser.add_argument("--tree", default=".anything-bench-tree")
    parser.add_argument("--output", default="benchmark-results.json")
    parser.add_argument("--anything", default=None)
    parser.add_argument("--keep-tree", action="store_true")
    parser.add_argument("--everything-settle-ms", type=int, default=2000)
    args = parser.parse_args()
    if args.files <= 0 or args.fanout <= 0 or args.iterations <= 0:
        raise SystemExit("files, fanout, and iterations must be positive")
    tree = Path(args.tree)
    generate_tree(tree, args.files, args.fanout)
    try:
        results = {
            "schema": 1,
            "dataset": {
                "kind": "deterministic generated file tree",
                "files": args.files,
                "fanout": args.fanout,
                "needle": args.needle,
                "name_rule": "indexes congruent to 0, 1, or 2 modulo 97 are needle_NNNNNN.txt; all others are file_NNNNNN.dat",
            },
            "competitors": {},
            "notes": [
                "Generation time is excluded from every measurement.",
                "python-os.walk and fd perform cold filesystem traversal; anything bench-index reports warm in-memory query latency and separately reports index construction.",
                "Everything is queried only when es or es.exe is available and the Everything service is already indexing the generated tree; its count can legitimately lag behind filesystem truth.",
                "No measurement in this script is a raw MFT scan benchmark unless the anything executable itself is performing one; bench-index is a deterministic synthetic index harness.",
            ],
        }
        anything = args.anything or default_anything()
        if anything:
            results["competitors"]["anything"] = anything_benchmark(anything, args.files, args.fanout, args.needle, args.iterations)
        else:
            results["competitors"]["anything"] = {"status": "skipped", "reason": "anything executable not found; build it or pass --anything"}
        results["competitors"]["python-os.walk"] = walkdir_benchmark(tree, args.needle, args.iterations)
        fd = shutil.which("fd")
        if fd:
            results["competitors"]["fd"] = subprocess_benchmark(
                [fd, "--color", "never", "--hidden", "--no-ignore", args.needle, str(tree)],
                args.iterations,
                "cold subprocess filesystem traversal per iteration",
            )
        else:
            results["competitors"]["fd"] = {"status": "skipped", "reason": "fd executable not found on PATH"}
        es = shutil.which("es") or shutil.which("es.exe")
        if es:
            if args.everything_settle_ms:
                time.sleep(args.everything_settle_ms / 1000)
            results["competitors"]["everything"] = subprocess_benchmark(
                [es, "-path", str(tree.resolve()), args.needle],
                args.iterations,
                "warm Everything index query through es.exe subprocess; service update latency is outside the measurement",
            )
        else:
            results["competitors"]["everything"] = {"status": "skipped", "reason": "es executable not found on PATH; Everything comparison requires Everything installed and running"}
        output = Path(args.output)
        output.write_text(json.dumps(results, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        print(json.dumps({"ok": True, "output": str(output), "competitors": {k: v.get("status", "unknown") for k, v in results["competitors"].items()}}, sort_keys=True))
    finally:
        if not args.keep_tree and tree.exists():
            marker = tree / ".anything-benchmark-tree"
            if marker.exists():
                shutil.rmtree(tree)

if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        print(json.dumps({"ok": False, "error": str(exc)}), file=sys.stderr)
        raise SystemExit(1)
