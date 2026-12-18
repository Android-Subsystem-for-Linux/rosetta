"""Public CPU benchmark runner (CoreMark, SciMark2, 7zz, SQLite speedtest1)."""

from __future__ import annotations

import json
import os
import re
import struct
import subprocess
import tempfile
import time
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from devtools_common.subprocess_util import shell_quote

from ..core.bazel import bazel_build_outputs, first_target_output
from ..core.context import DeviceContext
from ..core.native_runner import wait_until
from ..core.stats import (
    calc_median,
    copy_file,
    file_digest,
    run_benchmark_rounds,
    write_json,
)
from ..core.workspace import DeviceWorkspace
from ..x64.box64 import BOX64_BASE_ENV

_PT_INTERP = 3
_PEER_LABEL_RE = re.compile(r"^[a-z0-9-]+$")
_COREMARK_CRC_RE = re.compile(r"(?m)^(?:seedcrc|\[0\]crc(?:list|matrix|state))\s*: (0x[0-9a-f]+)$")


@dataclass(frozen=True)
class CpuBenchSpec:
    arguments: tuple[str, ...]
    unit: str
    higher_is_better: bool


CPUBENCH_RUNS: dict[str, CpuBenchSpec] = {
    # CoreMark's official performance run: iterations scale automatically (>= 10s).
    "coremark": CpuBenchSpec(("0x0", "0x0", "0x66", "0", "7", "1", "2000"), "iterations/s", True),
    # SciMark2 runs each kernel for at least 2 seconds by default.
    "scimark2": CpuBenchSpec((), "MFlops", True),
    "7zz": CpuBenchSpec(("b", "1", "-mmt1", "-md22"), "MIPS", True),
    # --verify hashes every query result; all sides must agree.
    "speedtest1": CpuBenchSpec(("--memdb", "--size", "100", "--verify"), "s", False),
}

CPUBENCH_BOX64_ENV: tuple[str, ...] = (*BOX64_BASE_ENV, "BOX64_NORCFILES=1")

CPUBENCH_GUEST_LIBS: tuple[str, ...] = (
    "ld-linux-aarch64.so.1",
    "libc.so.6",
    "libm.so.6",
    "libdl.so.2",
    "libpthread.so.0",
    "libresolv.so.2",
    "librt.so.1",
    "libgcc_s.so.1",
)


def is_static_elf(path: str | Path) -> bool:
    """Return True if an ELF executable has no PT_INTERP program header."""
    data = Path(path).read_bytes()
    if len(data) < 64 or data[:4] != b"\x7fELF":
        raise ValueError(f"inspect ELF {path}: invalid ELF header")
    ei_class = data[4]
    ei_data = data[5]
    endian = "<" if ei_data == 1 else ">" if ei_data == 2 else ""
    if not endian or ei_class not in (1, 2):
        raise ValueError(f"inspect ELF {path}: unsupported class={ei_class} data={ei_data}")
    if ei_class == 2:
        (e_phoff,) = struct.unpack_from(endian + "Q", data, 32)
        e_phentsize, e_phnum = struct.unpack_from(endian + "HH", data, 54)
    else:
        (e_phoff,) = struct.unpack_from(endian + "I", data, 28)
        e_phentsize, e_phnum = struct.unpack_from(endian + "HH", data, 42)
    for idx in range(e_phnum):
        offset = e_phoff + idx * e_phentsize
        if offset + 4 > len(data):
            raise ValueError(f"inspect ELF {path}: truncated program header table")
        (p_type,) = struct.unpack_from(endian + "I", data, offset)
        if p_type == _PT_INTERP:
            return False
    return True


def _copy_and_digest(src: str, dst: str) -> str:
    copy_file(src, dst, 0o755)
    return file_digest(src)


def cpubench_score(benchmark: str, output: str) -> tuple[float, str]:
    """Parse score and cross-side validation token from benchmark stdout."""

    def _field(pattern: str) -> str:
        match = re.search(pattern, output, flags=re.MULTILINE)
        if match is None:
            raise ValueError(f"missing {pattern!r}")
        return match.group(1)

    def _number(pattern: str) -> float:
        return float(_field(pattern))

    if benchmark == "coremark":
        if "Correct operation validated." not in output:
            raise ValueError("result not validated")
        crcs = _COREMARK_CRC_RE.findall(output)
        # Re-extract full matched lines to match original CRC check string.
        crc_lines = [m.group(0) for m in _COREMARK_CRC_RE.finditer(output)]
        _ = crcs
        return _number(r"^Iterations/Sec\s*: ([0-9.]+)$"), " ".join(crc_lines)
    if benchmark == "scimark2":
        for kernel in ("FFT", "SOR", "MonteCarlo", "Sparse matmult", "LU"):
            _number(rf"^{kernel}:?\s+Mflops:\s+([0-9.]+)")
        return _number(r"^Composite Score:\s+([0-9.]+)$"), ""
    if benchmark == "7zz":
        if "ERROR" in output:
            raise ValueError("the benchmark reported an error")
        return _number(r"^Tot:\s+\d+\s+\d+\s+(\d+)\s*$"), ""
    score = _number(r"^\s+TOTAL\.+\s+([0-9.]+)s$")
    verification_hash = _field(r"^Verification Hash: (.+)$")
    return score, verification_hash


@dataclass
class CPUBenchRunner:
    ctx: DeviceContext
    ws: DeviceWorkspace | None = None
    peers: dict[str, str] = field(default_factory=dict)
    sides: list[str] = field(default_factory=list)
    benchmarks: list[str] = field(default_factory=list)
    rounds: int = 3
    static_native: dict[str, bool] = field(default_factory=dict)
    checks: dict[str, str] = field(default_factory=dict)
    records: list[dict[str, Any]] = field(default_factory=list)

    def validate(
        self,
        peers: Sequence[str],
        sides: Sequence[str],
        benchmarks: Sequence[str],
        driver: str,
    ) -> None:
        labels: list[str] = []
        for item in peers:
            if "=" not in item:
                raise ValueError(f"--peer must be LABEL=PATH: {item}")
            label, path = item.split("=", 1)
            if not _PEER_LABEL_RE.match(label) or label in self.peers:
                raise ValueError(f"--peer labels must be unique and match [a-z0-9-]+: {item}")
            self.peers[label] = self.ctx.path(path)
            labels.append(label)
        self.sides = list(sides) if sides else ["native", "box64"]
        if not sides:
            for label in labels:
                self.sides.extend([f"a64:{label}", f"x64:{label}"])
        for side in self.sides:
            if side in ("native", "box64"):
                continue
            if ":" not in side:
                raise ValueError(f"unknown --side {side}")
            isa, label = side.split(":", 1)
            if isa not in ("a64", "x64") or label not in self.peers:
                raise ValueError(f"unknown --side {side}")
        self.benchmarks = (
            list(benchmarks) if benchmarks else ["coremark", "scimark2", "7zz", "speedtest1"]
        )
        for name in self.benchmarks:
            if name not in CPUBENCH_RUNS:
                raise ValueError(f"unknown --bench {name}")
        if not self.ctx.mask or self.rounds < 1:
            raise ValueError("give a --mask of at least two CPUs and a positive --rounds")
        if self.peers and not driver:
            raise ValueError("shim sides need --driver")

    def _shell(self, command: str) -> str:
        assert self.ws is not None
        try:
            return self.ws.adb.output("shell", command).strip()
        except Exception:
            return ""

    def _push_checked(self, local: str, name: str) -> None:
        assert self.ws is not None
        remote = self.ws.path(name)
        self.ws.adb.output("push", local, remote)
        expected: dict[str, str] = {}
        local_path = Path(local)
        if local_path.is_file():
            expected[remote] = file_digest(local_path)
        else:
            for p in sorted(local_path.rglob("*")):
                if p.is_file():
                    rel = p.relative_to(local_path).as_posix()
                    expected[f"{remote}/{rel}"] = file_digest(p)
        actual: dict[str, str] = {}
        for line in self._shell(f"find {remote} -type f -exec sha256sum {{}} +").splitlines():
            fields = line.split()
            if len(fields) == 2:
                actual[fields[1]] = fields[0]
        if expected != actual:
            raise RuntimeError(f"pushed {remote} differs from {local}")

    def _stage_ref_and_bins(
        self,
        outputs: Mapping[str, list[str]],
        glibc_dir: str,
        ref_dir: str,
        bin_dir: str,
        need_box64: bool,
    ) -> tuple[dict[str, str], dict[str, str], str]:
        binaries: dict[str, str] = {}
        guest_libs: dict[str, str] = {}
        for lib in CPUBENCH_GUEST_LIBS:
            guest_libs[lib] = _copy_and_digest(
                os.path.join(glibc_dir, lib), os.path.join(ref_dir, "lib", lib)
            )
        native_box64_sha = ""
        if need_box64:
            box64_path = first_target_output(outputs, "//tests/bench/cpu:native_box64")
            native_box64_sha = _copy_and_digest(box64_path, os.path.join(ref_dir, "box64"))
        for bench in self.benchmarks:
            for isa in ("aarch64", "x86_64"):
                src = first_target_output(outputs, f"//tests/bench/cpu:{bench}_{isa}")
                if isa == "aarch64":
                    self.static_native[bench] = is_static_elf(src)
                name = f"{bench}-{isa}"
                binaries[name] = _copy_and_digest(src, os.path.join(bin_dir, name))
        return binaries, guest_libs, native_box64_sha

    def _stage_hosted(
        self,
        stage: str,
        glibc_dir: str,
        bin_dir: str,
        driver: str,
        identity: dict[str, Any],
    ) -> None:
        assert self.ws is not None
        for isa, root_name in (("aarch64", "rootfs-a64"), ("x86_64", "rootfs-x64")):
            root_dir = os.path.join(stage, root_name)
            for bench in self.benchmarks:
                copy_file(
                    os.path.join(bin_dir, f"{bench}-{isa}"),
                    os.path.join(root_dir, "cpu", bench),
                    0o755,
                )
            if isa == "aarch64":
                for lib in CPUBENCH_GUEST_LIBS:
                    copy_file(
                        os.path.join(glibc_dir, lib),
                        os.path.join(root_dir, "lib", lib),
                        0o755,
                    )
            self._push_checked(root_dir, root_name)
        self.ws.push(driver, "hosted-probe")
        self.ws.push_android_libs(
            self.ctx,
            "android_release",
            "//framework/mimalloc:libmimalloc_so",
            "//framework/zstd:libzstd_so",
        )
        identity["driver"] = file_digest(driver)
        peers_map: dict[str, str] = identity["peers"]
        for label, path in self.peers.items():
            self.ws.push(path, f"peer-{label}")
            peers_map[label] = file_digest(path)

    def prepare(self, driver: str) -> None:
        assert self.ws is not None
        targets: list[str] = []
        for bench in self.benchmarks:
            targets.extend(
                [f"//tests/bench/cpu:{bench}_aarch64", f"//tests/bench/cpu:{bench}_x86_64"]
            )
        need_box64 = "box64" in self.sides
        if need_box64:
            targets.append("//tests/bench/cpu:native_box64")
        outputs, _ = bazel_build_outputs(self.ctx, "", *targets)
        glibc_dir = os.path.dirname(self.ctx.resolve_data("guest_libc"))
        with tempfile.TemporaryDirectory(prefix="cpubench-stage-") as stage:
            ref_dir = os.path.join(stage, "ref")
            bin_dir = os.path.join(stage, "bin")
            binaries, guest_libs, native_box64_sha = self._stage_ref_and_bins(
                outputs, glibc_dir, ref_dir, bin_dir, need_box64
            )
            self._push_checked(ref_dir, "ref")
            self._push_checked(bin_dir, "bin")
            meta = self.ctx.collect_device_meta(self.ws.adb, "", require_apk=False)
            identity: dict[str, Any] = {
                "device": self.ctx.serial,
                "kernel": self._shell("uname -r"),
                "cpu_mask": self.ctx.mask,
                "rounds": self.rounds,
                "sides": list(self.sides),
                "box64_environment": list(CPUBENCH_BOX64_ENV),
                "peers": {},
                "binaries": binaries,
                "guest_glibc": guest_libs,
                "properties": {
                    "ro.product.model": meta.model,
                    "ro.hardware": meta.hardware,
                    "ro.build.version.sdk": meta.sdk,
                    "ro.build.fingerprint": meta.build_fp,
                },
                "repository_head": meta.git_commit,
            }
            if native_box64_sha:
                identity["native_box64_sha256"] = native_box64_sha
            if self.peers:
                self._stage_hosted(stage, glibc_dir, bin_dir, driver, identity)
        identity["benchmarks"] = {
            name: list(CPUBENCH_RUNS[name].arguments) for name in self.benchmarks
        }
        write_json(os.path.join(self.ctx.report, "identity.json"), identity)

    def build_command(self, side: str, benchmark: str) -> str:
        assert self.ws is not None
        args = list(CPUBENCH_RUNS[benchmark].arguments)
        loader = ["ref/lib/ld-linux-aarch64.so.1", "--library-path", "ref/lib"]
        cd = f"cd {self.ws.dir} && "
        if side == "native":
            binary = f"bin/{benchmark}-aarch64"
            program = (
                [f"./{binary}", *args]
                if self.static_native.get(benchmark, False)
                else [*loader, binary, *args]
            )
            return cd + shell_quote(["taskset", self.ctx.mask, *program]) + " > out.txt 2> err.txt"
        if side == "box64":
            program = [
                "env",
                *CPUBENCH_BOX64_ENV,
                *loader,
                "ref/box64",
                f"bin/{benchmark}-x86_64",
                *args,
            ]
            return cd + shell_quote(["taskset", self.ctx.mask, *program]) + " > out.txt 2> err.txt"
        isa, label = side.split(":", 1)
        program = [
            "env",
            f"LD_LIBRARY_PATH={self.ws.dir}",
            "./hosted-probe",
            "-peer",
            f"./peer-{label}",
            "-rootfs",
            f"./rootfs-{isa}",
            "-data-dir",
            "./data",
            "-result",
            "./result.json",
            "-log",
            "./hosted.log",
            "-stdout",
            "./out.txt",
            "-stderr",
            "./err.txt",
            "-timeout",
            "30m",
            "--",
            f"/cpu/{benchmark}",
            *args,
        ]
        # Every run starts from an empty dataDir without prior persistent translations.
        return (
            cd
            + "rm -rf data out.txt err.txt result.json && mkdir data && "
            + shell_quote(["taskset", self.ctx.mask, *program])
            + " > /dev/null 2> driver.txt"
        )

    def _read_remote(self, name: str) -> bytes:
        assert self.ws is not None
        try:
            out = self.ws.adb.output("shell", f"cat {self.ws.path(name)}")
            return out.encode("utf-8", errors="replace")
        except Exception:
            return b""

    def measure(self, round_idx: int, benchmark: str, side: str) -> dict[str, Any]:
        assert self.ws is not None
        label = f"{round_idx}-{benchmark}-{side.replace(':', '-')}"
        self.ws.adb.check_screen_awake()
        directory = Path(self.ctx.report, label)
        directory.mkdir(parents=True, exist_ok=True)
        started = time.monotonic()
        rc = 1
        timed_out = False
        try:
            proc = subprocess.Popen(
                self.ws.adb.argv("shell", self.build_command(side, benchmark)),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            rc, timed_out = wait_until(proc, time.monotonic() + 40 * 60.0)
        except OSError:
            pass
        record: dict[str, Any] = {
            "round": round_idx,
            "benchmark": benchmark,
            "side": side,
            "exit": rc,
            "host_seconds": time.monotonic() - started,
        }
        output = self._read_remote("out.txt")
        (directory / "stdout").write_bytes(output)
        (directory / "stderr").write_bytes(self._read_remote("err.txt"))
        failed = rc != 0 or timed_out
        if ":" in side:
            hosted: dict[str, Any] = {}
            try:
                hosted = json.loads(
                    self._read_remote("result.json").decode("utf-8", errors="replace")
                )
            except Exception:
                pass
            record["hosted"] = hosted
            guest_exit = hosted.get("guest_exit")
            if guest_exit is None or float(guest_exit) != 0:
                failed = True
            if failed:
                (directory / "driver.txt").write_bytes(self._read_remote("driver.txt"))
                (directory / "hosted.log").write_bytes(self._read_remote("hosted.log"))
        write_json(directory / "result.json", record)
        if failed:
            raise RuntimeError(f"{label} failed; see {directory}")
        score, check = cpubench_score(benchmark, output.decode("utf-8", errors="replace"))
        prev = self.checks.get(benchmark)
        if prev is not None and prev != check:
            raise RuntimeError(f"{label}: check value {check!r} differs from {prev!r}")
        self.checks[benchmark] = check
        record["score"] = score
        print(f"{label} {score:g} {CPUBENCH_RUNS[benchmark].unit}")
        return record

    def summarize(self) -> None:
        summary: dict[str, Any] = {}
        for bench in self.benchmarks:
            spec = CPUBENCH_RUNS[bench]
            samples: dict[str, list[float]] = {}
            medians: dict[str, float] = {}
            for side in self.sides:
                vals = [
                    float(r["score"])
                    for r in self.records
                    if r["benchmark"] == bench and r["side"] == side
                ]
                samples[side] = vals
                medians[side] = calc_median(vals)
            item: dict[str, Any] = {
                "unit": spec.unit,
                "higher_is_better": spec.higher_is_better,
                "samples": samples,
                "median": medians,
            }
            line = f"{bench} {spec.unit}" + "".join(
                f" {side}={medians[side]:.2f}" for side in self.sides
            )
            print(line)
            for key, ref, prefix in (
                ("speed_vs_native", "native", ""),
                ("speed_vs_box64", "box64", "x64:"),
            ):
                if ref not in medians:
                    continue
                speeds: dict[str, float] = {}
                parts = [f"   {key}"]
                for side in self.sides:
                    if side != ref and side.startswith(prefix):
                        ratio = medians[side] / medians[ref]
                        val = ratio if spec.higher_is_better else 1.0 / ratio
                        speeds[side] = val
                        parts.append(f"{side}={val:.3f}")
                if speeds:
                    item[key] = speeds
                    print(" ".join(parts))
            summary[bench] = item
        write_json(os.path.join(self.ctx.report, "summary.json"), summary)


def run_cpubench(
    ctx: DeviceContext,
    *,
    driver: str,
    peers: Sequence[str],
    sides: Sequence[str],
    benchmarks: Sequence[str],
    rounds: int,
) -> None:
    runner = CPUBenchRunner(ctx=ctx, rounds=rounds)
    runner.validate(peers, sides, benchmarks, driver)
    with DeviceWorkspace.open(ctx) as ws:
        runner.ws = ws
        runner.prepare(ctx.path(driver) if driver else "")

        def _measure_step(round_idx: int, bench: str, side: str) -> None:
            record = runner.measure(round_idx, bench, side)
            runner.records.append(record)
            write_json(os.path.join(ctx.report, "records.json"), runner.records)

        run_benchmark_rounds(runner.rounds, runner.benchmarks, runner.sides, _measure_step)
    runner.summarize()
