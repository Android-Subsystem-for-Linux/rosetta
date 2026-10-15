#!/usr/bin/env python3
"""独立 AArch64 控制流候选实验。不会安装 APK，不代表产品性能。"""

import argparse
import hashlib
import json
import subprocess
from pathlib import Path


class Experiment:
    MODES = (
        "native", "hash", "dense", "dense_proven", "sparse", "sparse_proven",
        "compact", "gateway", "gateway_bti", "affine", "pic1", "pic4",
    )
    CASES = (
        (1, 16, "cycle", 16), (4, 16, "cycle", 16), (4, 16, "random", 16),
        (64, 16, "random", 16), (512, 16, "random", 16),
        (1024, 16, "random", 16), (8192, 16, "random", 16),
        (64, 4096, "random", 16), (256, 4096, "random", 16),
        (8192, 4096, "random", 16), (512, 64, "random", 256),
        (4096, 256, "random", 256), (4, 16, "skew90", 16),
        (64, 16, "skew90", 16),
    )

    def __init__(self, arguments):
        self.args = arguments
        self.source = Path(__file__).resolve().parent
        self.out = arguments.out.resolve()
        self.out.mkdir(parents=True, exist_ok=True)
        self.adb = [arguments.adb, "-s", arguments.device]
        self.remote = "/data/local/tmp/rosetta-controlflow-research"

    def command(self, command, timeout=120):
        result = subprocess.run(command, capture_output=True, text=True, timeout=timeout)
        if result.returncode:
            raise RuntimeError(f"{command}: {result.returncode}\n{result.stdout}\n{result.stderr}")
        return result.stdout

    def build(self):
        identities = {}
        self.command(self.adb + ["shell", "mkdir", "-p", self.remote])
        for name, sources in {
            "lookup": ("lookup.c", "lookup.S"),
            "returns": ("returns.c", "returns.S"),
            "space": ("space.c",),
        }.items():
            output = self.out / name
            self.command([
                str(self.args.clang), "-O3", "-g0", "-Wall", "-Wextra", "-Werror",
                "-fPIE", "-pie", *[str(self.source / item) for item in sources],
                "-o", str(output),
            ])
            self.command(self.adb + ["push", str(output), f"{self.remote}/{name}"])
            self.command(self.adb + ["shell", "chmod", "755", f"{self.remote}/{name}"])
            identities[name] = hashlib.sha256(output.read_bytes()).hexdigest()
        identity = {
            "device": self.args.device,
            "model": self.command(self.adb + ["shell", "getprop", "ro.product.model"]).strip(),
            "sdk": self.command(self.adb + ["shell", "getprop", "ro.build.version.sdk"]).strip(),
            "page_bytes": self.command(self.adb + ["shell", "getconf", "PAGESIZE"]).strip(),
            "build": "standalone NDK clang -O3 -g0; no APK",
            "compiler": self.command([str(self.args.clang), "--version"]),
            "ELFs": identities,
            "arguments": {k: str(v) if isinstance(v, Path) else v for k, v in vars(self.args).items()},
            "sources": {
                file.name: hashlib.sha256(file.read_bytes()).hexdigest()
                for file in sorted(self.source.iterdir()) if file.suffix in (".c", ".S", ".py")
            },
        }
        (self.out / "identity.json").write_text(json.dumps(identity, indent=2) + "\n")

    def lookup(self):
        groups = [(self.args.cpu, 1, self.CASES)]
        if self.args.full:
            groups += [
                (self.args.small_cpu, 1, [self.CASES[i] for i in (0, 2, 5, 6, 8, 11, 12, 13)]),
                (self.args.cpu, 2, [self.CASES[i] for i in (2, 5, 8, 11)]),
            ]
        with (self.out / "lookup.jsonl").open("w") as output:
            for cpu, threads, cases in groups:
                for turn in range(2):
                    for count, stride, order, body in cases:
                        for mode in self.MODES[::1 if turn == 0 else -1]:
                            text = self.command(self.adb + [
                                "shell", f"{self.remote}/lookup", mode, str(count), str(stride),
                                order, str(self.args.iterations), str(threads), str(cpu), str(body), "4",
                            ])
                            for line in text.splitlines():
                                row = json.loads(line)
                                row["turn"] = turn
                                output.write(json.dumps(row) + "\n")
                            output.flush()
                        print(f"lookup CPU {cpu}, threads {threads}, targets {count}, stride {stride}, {order}", flush=True)

    def returns(self):
        with (self.out / "returns.jsonl").open("w") as output:
            for cpu in [self.args.cpu, self.args.small_cpu] if self.args.full else [self.args.cpu]:
                output.write(self.command(self.adb + ["shell", f"{self.remote}/returns", str(cpu)]))

    def space(self):
        (self.out / "space.jsonl").write_text(self.command(self.adb + ["shell", f"{self.remote}/space"]))

    def pmu(self):
        out = self.out / "pmu"
        out.mkdir(exist_ok=True)
        for count, stride, order in [(1, 16, "cycle"), (4, 16, "random"), (256, 4096, "random"), (8192, 4096, "random")]:
            for mode in ("native", "hash", "dense", "compact", "gateway", "pic4"):
                for event in ("cpu-cycles", "instructions", "branch-misses"):
                    # A single event per run: this phone multiplexes even three events.
                    command = self.adb + [
                        "shell", "simpleperf", "stat", "-e", event, "--", f"{self.remote}/lookup",
                        mode, str(count), str(stride), order, "10000000", "1", str(self.args.cpu), "16", "2",
                    ]
                    result = subprocess.run(command, capture_output=True, text=True, timeout=120)
                    path = out / f"{count}-{stride}-{order}-{mode}-{event}.log"
                    path.write_text(result.stdout + result.stderr)
                    if result.returncode:
                        raise RuntimeError(f"PMU unavailable; see {path}")

    @classmethod
    def main(cls):
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("--device", required=True)
        parser.add_argument("--clang", type=Path, required=True, help="NDK aarch64-linux-android26-clang")
        parser.add_argument("--out", type=Path, required=True)
        parser.add_argument("--adb", default="adb")
        parser.add_argument("--cpu", type=int, default=7)
        parser.add_argument("--small-cpu", type=int, default=0)
        parser.add_argument("--iterations", type=int, default=1000000)
        parser.add_argument("--full", action="store_true", help="add small CPU and two-thread measurements")
        parser.add_argument("--pmu", action="store_true", help="requires device simpleperf and accessible PMU")
        parser.add_argument("--suite", choices=("all", "lookup", "returns", "space"), default="all")
        args = parser.parse_args()
        if not 1 <= args.iterations <= 100000000 or args.cpu < 1 or args.small_cpu < 0:
            parser.error("invalid CPU or iteration count")
        experiment = cls(args)
        experiment.build()
        for suite in ("lookup", "returns", "space"):
            if args.suite in ("all", suite):
                getattr(experiment, suite)()
        if args.pmu:
            experiment.pmu()


if __name__ == "__main__":
    Experiment.main()
