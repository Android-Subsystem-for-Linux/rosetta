#!/usr/bin/env python3
"""运行产品 Engine 的独立算法对照；不安装 APK，不启动 Sentry。"""
from __future__ import annotations

import argparse
import hashlib
import json
import statistics
import shutil
import subprocess
import time
from pathlib import Path


class AlgorithmRun:
    SUITE_WATCHDOG_SECONDS = 1800

    def __init__(self, args: argparse.Namespace):
        self.args = args
        self.adb = ["adb", "-s", args.device]

    def command(self, *args: str, timeout: int = 300) -> subprocess.CompletedProcess:
        return subprocess.run(self.adb + list(args), capture_output=True, text=True, timeout=timeout)

    def check(self, *args: str) -> str:
        result = self.command(*args)
        if result.returncode:
            raise RuntimeError(f"{args}: {result.returncode}\n{result.stderr}")
        return result.stdout.strip()

    def run(self) -> None:
        args = self.args
        args.out.mkdir(parents=True, exist_ok=False)
        digest = hashlib.sha256(args.binary.read_bytes()).hexdigest()
        shutil.copy2(args.binary, args.out / "dbt_probe")
        shutil.copy2(__file__, args.out / "run_algorithms.py")
        remote = f"/data/local/tmp/a64shim-algorithms-{digest[:16]}"
        self.check("push", str(args.binary), remote)
        self.check("shell", "chmod", "755", remote)
        assert self.check("shell", "sha256sum", remote).split()[0] == digest
        identity = {
            "binary_sha256": digest,
            "runner_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
            "profile": args.profile,
            "device": args.device,
            "model": self.check("shell", "getprop", "ro.product.model"),
            "soc": self.check("shell", "getprop", "ro.soc.model"),
            "sdk": self.check("shell", "getprop", "ro.build.version.sdk"),
            "cpus": args.cpu,
            "passes": args.passes,
            "repetitions": args.repetitions,
            "suite_watchdog_seconds": self.SUITE_WATCHDOG_SECONDS,
            "scope": "standalone product Engine; same-process native pairing; no Sentry or APK installation",
        }
        (args.out / "identity.json").write_text(json.dumps(identity, indent=2) + "\n")
        records = []
        source_reference = None
        for turn in range(args.repetitions):
            for cpu in args.cpu if turn % 2 == 0 else reversed(args.cpu):
                prefix = args.out / f"cpu{cpu}-{turn}"
                print(f"START cpu={cpu} turn={turn}", flush=True)
                started = time.monotonic()
                result = self.command("shell", "timeout", str(self.SUITE_WATCHDOG_SECONDS), remote,
                                      "algorithms", str(cpu), str(args.passes),
                                      timeout=self.SUITE_WATCHDOG_SECONDS + 60)
                prefix.with_suffix(".stdout").write_text(result.stdout)
                prefix.with_suffix(".stderr").write_text(result.stderr)
                prefix.with_suffix(".result.json").write_text(json.dumps({
                    "rc": result.returncode, "wall_s": time.monotonic() - started,
                }, indent=2) + "\n")
                if result.returncode:
                    raise RuntimeError(result.stderr)
                lines = [json.loads(line) for line in result.stdout.splitlines()]
                meta = [r for r in lines if r["suite"] == "algorithm_metadata"]
                rows = [r for r in lines if r["suite"] == "algorithms"]
                cases = {(r["kernel"], r["nodes"]): r for r in meta}
                assert len(cases) == len(meta) == 16
                assert all(m["native_pc"] == 0x10000 and m["shared_data_stack"] for m in meta)
                assert all(m["debug_assertions"] == (args.profile == "debug") for m in meta)
                assert all(m["contract_scope"] == "all" and m["stable_batches"] == 64 and 64 <= m["warmups"] <= 320 for m in meta)
                expected = {(k, n, s, phase, p) for k, n in cases for s in ["native", "engine"]
                            for phase, count in [("first", 1), ("steady", args.passes)] for p in range(count)}
                assert len(rows) == len(expected)
                assert {(r["kernel"], r["nodes"], r["side"], r["phase"], r["pass"]) for r in rows} == expected
                source = {k: (m["source_fnv64"], m["source_words"], m["repeats"]) for k, m in cases.items()}
                if source_reference is None:
                    source_reference = source
                else:
                    assert source == source_reference
                for r in rows:
                    m = cases[r["kernel"], r["nodes"]]
                    checksum = r["nodes"] * (r["nodes"] - 1) // 2 * r["repeats"]
                    if r["kernel"] == "empty":
                        checksum = 0
                    elif r["kernel"] == "pointer_quad":
                        checksum *= 4
                    assert r["checksum"] == checksum and r["repeats"] == m["repeats"]
                    minimum = 0 if r["kernel"] == "empty" and r["side"] == "native" else 1
                    assert r["cpu"] == cpu and r["ns"] >= minimum and r["cpu_ns"] >= minimum
                    r["turn"] = turn
                records.extend(rows)
                (args.out / "records.json").write_text(json.dumps(records, indent=2) + "\n")
                print(f"PASS cpu={cpu} turn={turn} records={len(rows)}", flush=True)
        summary = []
        for cpu in args.cpu:
            for kernel, nodes in sorted(source_reference):
                d = {"cpu": cpu, "kernel": kernel, "nodes": nodes}
                for side in ["native", "engine"]:
                    selected = [r for r in records if r["cpu"] == cpu and r["kernel"] == kernel
                                and r["nodes"] == nodes and r["side"] == side and r["phase"] == "steady"]
                    d[side] = {field: statistics.median(r[field] for r in selected) for field in ["ns", "cpu_ns"]}
                    d[side]["wall_range_ns"] = [min(r["ns"] for r in selected), max(r["ns"] for r in selected)]
                if kernel != "empty":
                    d["wall_ratio"] = d["engine"]["ns"] / d["native"]["ns"]
                    d["cpu_ratio"] = d["engine"]["cpu_ns"] / d["native"]["cpu_ns"]
                summary.append(d)
        (args.out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", required=True)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--profile", choices=["debug", "release"], required=True)
    parser.add_argument("--cpu", type=int, action="append", required=True)
    parser.add_argument("--passes", type=int, default=12)
    parser.add_argument("--repetitions", type=int, default=2)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if not 4 <= args.passes <= 100 or args.repetitions < 1 or len(set(args.cpu)) != len(args.cpu):
        parser.error("轮次须为4～100，重复数为正，CPU不得重复")
    AlgorithmRun(args).run()


if __name__ == "__main__":
    main()
