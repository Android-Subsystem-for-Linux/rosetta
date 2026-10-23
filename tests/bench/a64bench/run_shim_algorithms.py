#!/usr/bin/env python3
"""原16输入通过新shim真实Hosted引擎配对；不安装APK，不启动Sentry。"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import shlex
import shutil
import statistics
import subprocess
import time
from pathlib import Path


class AlgorithmRun:
    WATCHDOG = 1800
    TEST = "runtime::tests::hosted::algorithms::actual_engine_algorithm_probe"
    CASES = [("empty", 8192)] + [
        (kernel, nodes)
        for kernel in ["recursive_tree", "pointer_walk", "pointer_quad", "linear_scan", "register_stride"]
        for nodes in [8192, 131072, 262144]
    ]

    def __init__(self, args):
        self.args = args
        self.adb = ["adb", "-s", args.device]
        self.records = []
        self.sources = {}

    def command(self, *args, timeout=60):
        return subprocess.run(self.adb + list(args), capture_output=True, text=True, timeout=timeout)

    def check(self, *args):
        result = self.command(*args)
        if result.returncode:
            raise RuntimeError(f"{args}: {result.returncode}\n{result.stderr}")
        return result.stdout.strip()

    def validate(self, text, kernel, nodes, cpu):
        rows = [json.loads(line) for line in text.splitlines() if line.startswith('{"suite":')]
        metadata = [row for row in rows if row["suite"] == "shim_algorithm_metadata"]
        samples = [row for row in rows if row["suite"] == "shim_algorithms"]
        assert len(metadata) == 1
        meta = metadata[0]
        assert (meta["kernel"], meta["nodes"], meta["cpu"]) == (kernel, nodes, cpu)
        assert meta["debug_assertions"] == (self.args.profile == "debug")
        assert meta["lifecycle"] == "one-input-per-process" and meta["queue_handoff_in_timing"]
        assert meta["native_cache_and_source_guards"] and meta["shared_data_stack"]
        assert meta["native_pc"] == 0x10000 and meta["native_tid"] != meta["engine_tid"]
        assert meta["stack_offset"] == self.args.stack_offset
        assert meta["layout_diagnostic"] == (self.args.stack_offset != 4096)
        assert meta["entry_mode"] == "actual_slow_queue" and meta["queue_fast_path_disabled"]
        assert meta["tc_sentry_fast_path"] == 0 and meta["empty_includes_enqueue_futex"]
        assert meta["first_input_includes_test_only_point_checks"] and meta["publication_epoch"] > 0
        assert meta["contract_scope"] == "all-published" and meta["stable_batches"] == 64
        assert 64 <= meta["warmups"] <= 320 and meta["indexed_entries"] > 0
        repeats = 1 if kernel == "empty" else 40 if kernel == "recursive_tree" else (
            1048576 if kernel.startswith("pointer_") else 4194304) // nodes
        assert meta["repeats"] == repeats
        checksum = 0 if kernel == "empty" else nodes * (nodes - 1) // 2 * repeats
        if kernel == "pointer_quad":
            checksum *= 4
        expected = {(side, phase, index) for side in ["native", "engine"]
                    for phase, indices in [("first", range(1)), ("warmup", range(1, meta["warmups"] + 1)),
                                           ("steady", range(self.args.passes))] for index in indices}
        assert len(samples) == len(expected)
        assert {(row["side"], row["phase"], row["pass"]) for row in samples} == expected
        source = (meta["source_fnv64"], meta["source_words"], meta["data_fnv64"], meta["compiler_fingerprint"])
        assert self.sources.setdefault((kernel, nodes), source) == source
        for row in samples:
            assert (row["kernel"], row["nodes"], row["repeats"], row["cpu"]) == (kernel, nodes, repeats, cpu)
            assert row["checksum"] == checksum and row["cpu_before"] == row["cpu_after"] == cpu
            minimum = 0 if kernel == "empty" and row["side"] == "native" else 1
            assert row["ns"] >= minimum and row["cpu_ns"] >= minimum
        return meta, samples

    def run(self):
        args = self.args
        args.out.mkdir(parents=True, exist_ok=False)
        shutil.copy2(args.binary, args.out / "shim-tests")
        shutil.copy2(__file__, args.out / "run_shim_algorithms.py")
        digest = hashlib.sha256(args.binary.read_bytes()).hexdigest()
        identity = {"binary_sha256": digest, "profile": args.profile, "device": args.device,
                    "cpus": args.cpu, "passes": args.passes, "repetitions": args.repetitions,
                    "suite_watchdog_seconds": self.WATCHDOG, "inputs_per_suite": 16,
                    "stack_offset": args.stack_offset, "layout_diagnostic": args.stack_offset != 4096,
                    "entry_mode": "actual slow Queue, not default product fastpath",
                    "lifecycle": "one input per fresh test process; native and actual Executor in that process",
                    "scope": "DBT only; actual State.entry/Code/native guards; no Sentry or APK",
                    "model": self.check("shell", "getprop", "ro.product.model"),
                    "soc": self.check("shell", "getprop", "ro.soc.model")}
        (args.out / "identity.json").write_text(json.dumps(identity, indent=2) + "\n")
        remote = self.check("shell", "mktemp", "-d", "/data/local/tmp/shim-algorithms.XXXXXX")
        assert remote.startswith("/data/local/tmp/shim-algorithms.")
        try:
            self.check("push", str(args.binary), remote + "/tests")
            self.check("shell", "chmod", "755", remote + "/tests")
            assert self.check("shell", "sha256sum", remote + "/tests").split()[0] == digest
            metadata = []
            for turn in range(args.repetitions):
                for cpu in args.cpu if turn % 2 == 0 else reversed(args.cpu):
                    deadline = time.monotonic() + self.WATCHDOG
                    cases = self.CASES if turn % 2 == 0 else list(reversed(self.CASES))
                    for kernel, nodes in cases:
                        case = args.out / f"cpu{cpu}-{turn}" / f"{kernel}-{nodes}"
                        case.mkdir(parents=True)
                        device_case = f"{remote}/cpu{cpu}-{turn}/{kernel}-{nodes}"
                        remaining = int(deadline - time.monotonic())
                        assert 1 <= remaining <= self.WATCHDOG, "complete16 suite watchdog exhausted"
                        argv = ["timeout", str(remaining), "env", "-u", "SHIM_EMIT_DIR",
                                f"SHIM_BENCH_CPU={cpu}", f"SHIM_ALGORITHM_PASSES={args.passes}", f"SHIM_ALGORITHM_STACK_OFFSET={args.stack_offset}",
                                f"SHIM_ALGORITHM_BUDGET_SECONDS={remaining}", f"SHIM_ALGORITHM_CASE={kernel}:{nodes}",
                                f"SHIM_ALGORITHM_DIR={device_case}", remote + "/tests",
                                self.TEST, "--exact", "--ignored", "--test-threads=1", "--nocapture"]
                        (case / "command.json").write_text(json.dumps(argv, indent=2) + "\n")
                        print(f"START cpu={cpu} turn={turn} {kernel}:{nodes}", flush=True)
                        started = time.monotonic()
                        try:
                            result = self.command("shell", shlex.join(argv), timeout=remaining + 15)
                        except subprocess.TimeoutExpired as error:
                            for filename, raw in [("stdout", error.stdout), ("stderr", error.stderr)]:
                                (case / filename).write_text(raw.decode() if isinstance(raw, bytes) else raw or "")
                            (case / "result.json").write_text(json.dumps({"transport_timeout": True,
                                "suite_remaining_seconds": remaining}, indent=2) + "\n")
                            raise
                        (case / "stdout").write_text(result.stdout)
                        (case / "stderr").write_text(result.stderr)
                        (case / "result.json").write_text(json.dumps({
                            "rc": result.returncode, "process_wall_s": time.monotonic() - started,
                            "suite_remaining_seconds": remaining}, indent=2) + "\n")
                        pulled = self.command("pull", device_case, str(case / "artifacts"))
                        (case / "pull.log").write_text(pulled.stdout + pulled.stderr)
                        assert result.returncode == 0, result.stderr + result.stdout
                        assert pulled.returncode == 0
                        meta, samples = self.validate(result.stdout, kernel, nodes, cpu)
                        meta.update(turn=turn)
                        metadata.append(meta)
                        for row in samples:
                            row.update(turn=turn)
                        self.records.extend(samples)
                        print(f"PASS cpu={cpu} turn={turn} {kernel}:{nodes}", flush=True)
            assert len(metadata) == 16 * len(args.cpu) * args.repetitions
            (args.out / "metadata.json").write_text(json.dumps(metadata, indent=2) + "\n")
            (args.out / "records.json").write_text(json.dumps(self.records, indent=2) + "\n")
            self.summarize(metadata)
        finally:
            pattern = "^" + re.escape(remote + "/tests") + "([[:space:]]|$)"
            deadline = time.monotonic() + 5
            attempts = []
            while True:
                alive = self.command("shell", shlex.join(["pgrep", "-f", pattern]))
                if alive.returncode == 1:
                    break
                assert alive.returncode == 0, alive.stderr
                assert time.monotonic() < deadline, "task benchmark process did not exit"
                stopped = self.command("shell", shlex.join(["pkill", "-f", "-l", "KILL", pattern]))
                attempts.append({"returncode": stopped.returncode, "stdout": stopped.stdout, "stderr": stopped.stderr})
                time.sleep(0.05)
            cleanup = self.command("shell", "rm", "-rf", remote)
            (args.out / "cleanup.log").write_text(cleanup.stdout + cleanup.stderr)
            assert cleanup.returncode == 0, cleanup.stderr
            absent = self.command("shell", "test", "!", "-e", remote)
            assert absent.returncode == 0
            (args.out / "cleanup.json").write_text(json.dumps({
                "remote": remote, "task_processes_absent": True, "directory_absent": True,
                "stop_attempts": attempts
            }, indent=2) + "\n")

    def summarize(self, metadata):
        summary = []
        for cpu in self.args.cpu:
            for kernel, nodes in self.CASES:
                row = {"cpu": cpu, "kernel": kernel, "nodes": nodes, "stack_offset": self.args.stack_offset,
                       "layout_diagnostic": self.args.stack_offset != 4096}
                observed = [m for m in metadata if (m["cpu"], m["kernel"], m["nodes"]) == (cpu, kernel, nodes)]
                for field in ["executor_initialization_ns", "other_preparation_ns"]:
                    row[field] = statistics.median(m[field] for m in observed)
                row["warmups_range"] = [min(m["warmups"] for m in observed), max(m["warmups"] for m in observed)]
                for side in ["native", "engine"]:
                    selected = [r for r in self.records if (r["cpu"], r["kernel"], r["nodes"], r["side"], r["phase"])
                                == (cpu, kernel, nodes, side, "steady")]
                    row[side] = {key: statistics.median(r[key] for r in selected) for key in ["ns", "cpu_ns"]}
                    row[side]["wall_range_ns"] = [min(r["ns"] for r in selected), max(r["ns"] for r in selected)]
                    row[side]["cpu_range_ns"] = [min(r["cpu_ns"] for r in selected), max(r["cpu_ns"] for r in selected)]
                    first = [r for r in self.records if (r["cpu"], r["kernel"], r["nodes"], r["side"], r["phase"])
                             == (cpu, kernel, nodes, side, "first")]
                    row[side]["first_ns"] = statistics.median(r["ns"] for r in first)
                    row[side]["first_cpu_ns"] = statistics.median(r["cpu_ns"] for r in first)
                if kernel != "empty":
                    row["wall_ratio"] = row["engine"]["ns"] / row["native"]["ns"]
                    row["cpu_ratio"] = row["engine"]["cpu_ns"] / row["native"]["cpu_ns"]
                summary.append(row)
        (self.args.out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", required=True)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--profile", choices=["debug", "release"], required=True)
    parser.add_argument("--cpu", type=int, action="append", required=True)
    parser.add_argument("--passes", type=int, default=8)
    parser.add_argument("--stack-offset", type=int, choices=[4096, 4080], default=4096)
    parser.add_argument("--repetitions", type=int, default=2)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if not 4 <= args.passes <= 100 or args.repetitions < 1 or min(args.cpu) < 0 or len(set(args.cpu)) != len(args.cpu):
        parser.error("passes=4..100，repetitions>0，CPU非负且不重复")
    AlgorithmRun(args).run()
