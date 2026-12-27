#!/usr/bin/env python3
"""可复现的言序 1.5 LTS vs 2.0 基准对比脚本。

测量项：
1. Release 二进制体积（完整工具链 `yanxu` 与 `--no-default-features` 精简 `yanxu-runtime`）
2. 冷启动延迟（`cold_start.yx`，多轮中位数）
3. 共同核心工作负载执行耗时（`factorial_loop.yx`、`sum_loop.yx`、`container_throughput.yx`）
4. 言序 2.0 现代特性工作负载（`v2_adt_match.yx`）
5. 内建 `yanxu 基准 20` 字节码 VM 微基准
"""

import argparse
import json
import os
import platform
import statistics
import subprocess
import sys
import time
from pathlib import Path


def measure_median_ms(cmd, runs: int, warmup: int = 1):
    last_out = ""
    for _ in range(warmup):
        p = subprocess.run(cmd, capture_output=True, text=True, check=True)
        last_out = p.stdout.strip()
    samples = []
    for _ in range(runs):
        t0 = time.perf_counter()
        p = subprocess.run(cmd, capture_output=True, text=True, check=True)
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        last_out = p.stdout.strip()
        samples.append(elapsed_ms)
    return {
        "median_ms": round(statistics.median(samples), 3),
        "min_ms": round(min(samples), 3),
        "max_ms": round(max(samples), 3),
        "output": last_out,
    }


def file_size_info(path: Path):
    size = path.stat().st_size
    return {"bytes": size, "mib": round(size / (1024 * 1024), 2)}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--v2-yanxu", required=True)
    parser.add_argument("--v2-runtime", required=True)
    parser.add_argument("--v15-yanxu")
    parser.add_argument("--v15-runtime")
    parser.add_argument("--out-json")
    args = parser.parse_args()

    suites_dir = Path(__file__).resolve().parent / "suites"
    v2_yanxu = Path(args.v2_yanxu).resolve()
    v2_runtime = Path(args.v2_runtime).resolve()

    report = {
        "host": {
            "system": platform.system(),
            "machine": platform.machine(),
            "python": platform.python_version(),
            "cpu_count": os.cpu_count(),
        },
        "binaries": {
            "v2_yanxu": file_size_info(v2_yanxu),
            "v2_runtime": file_size_info(v2_runtime),
        },
        "workloads": {},
    }

    if args.v15_yanxu:
        report["binaries"]["v15_yanxu"] = file_size_info(Path(args.v15_yanxu).resolve())
    if args.v15_runtime:
        report["binaries"]["v15_runtime"] = file_size_info(Path(args.v15_runtime).resolve())

    common_suites = [
        ("cold_start", suites_dir / "cold_start.yx", 15, 2),
        ("factorial_loop", suites_dir / "factorial_loop.yx", 7, 1),
        ("sum_loop", suites_dir / "sum_loop.yx", 7, 1),
        ("container_throughput", suites_dir / "container_throughput.yx", 7, 1),
    ]

    for name, script, runs, warmup in common_suites:
        v2_res = measure_median_ms(
            [str(v2_yanxu), "--max-steps", "20000000", str(script)],
            runs=runs,
            warmup=warmup,
        )
        entry = {"v2": v2_res}
        if args.v15_yanxu:
            v15_res = measure_median_ms(
                [str(Path(args.v15_yanxu).resolve()), "--max-steps", "20000000", str(script)],
                runs=runs,
                warmup=warmup,
            )
            if v15_res["output"] != v2_res["output"]:
                raise SystemExit(
                    f"Output mismatch on {name}: v15={v15_res['output']!r} vs v2={v2_res['output']!r}"
                )
            entry["v15"] = v15_res
            entry["speedup_vs_v15"] = round(v15_res["median_ms"] / max(v2_res["median_ms"], 0.001), 2)
        report["workloads"][name] = entry

    # V2-native workload (ADT enum + exhaustive match + 64-bit bitwise)
    v2_adt = measure_median_ms(
        [str(v2_yanxu), "--max-steps", "20000000", str(suites_dir / "v2_adt_match.yx")],
        runs=7,
        warmup=1,
    )
    report["workloads"]["v2_adt_match"] = {"v2": v2_adt}

    # Built-in `yanxu 基准 30` VM microbenchmark
    v2_builtin = subprocess.run(
        [str(v2_yanxu), "基准", "30"], capture_output=True, text=True, check=True
    ).stdout.strip()
    report["builtin_benchmark"] = {"v2": v2_builtin}
    if args.v15_yanxu:
        v15_builtin = subprocess.run(
            [str(Path(args.v15_yanxu).resolve()), "基准", "30"],
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        report["builtin_benchmark"]["v15"] = v15_builtin

    text = json.dumps(report, ensure_ascii=False, indent=2)
    print(text)
    if args.out_json:
        Path(args.out_json).write_text(text + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
