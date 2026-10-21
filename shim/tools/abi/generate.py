#!/usr/bin/env python3
"""Regenerate the hosted ABI from the existing android/arm64 Go packages."""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
import emit
import inputs
import target as android_target


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--check", action="store_true", help="check repository sources without invoking Go")
    args = parser.parse_args()
    tools = Path(__file__).resolve().parent
    repo = tools.parents[2]
    output = args.output or repo / "shim/abi"
    if args.check:
        inputs.check(repo, json.loads((output / "hosted_arm64.sources.json").read_text()))
        print("ABI repository source closure matches")
        return
    report = args.report or repo / "tests/build/reports/shim-abi-generation"
    report.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="generation-", dir=report.resolve()))
    base = os.environ.copy()
    for key in ("GOOS", "GOARCH", "GOARM", "GOARM64", "GOFLAGS", "CGO_ENABLED"):
        base.pop(key, None)
    base["GOTOOLCHAIN"] = "local"
    base.setdefault("GOCACHE", "/private/tmp/rosetta-shim-abi-go-cache")
    commands = []

    def run(command, label, env=base):
        result = subprocess.run(command, cwd=repo / "core", env=env, text=True, capture_output=True, check=False)
        (work / (label + ".stdout")).write_text(result.stdout)
        (work / (label + ".stderr")).write_text(result.stderr)
        commands.append({"argv": command, "exit_code": result.returncode})
        inputs.write(work / "commands.json", commands)
        if result.returncode:
            raise RuntimeError(f"{label} failed: {result.stderr}")
        return result.stdout, result.stderr

    environment = json.loads(run(["go", "env", "-json", "GOROOT", "GOVERSION", "GOHOSTOS", "GOHOSTARCH", "GOTOOLDIR"], "environment")[0])
    identity = {key.lower(): value for key, value in environment.items() if key != "GOROOT" and key != "GOTOOLDIR"}
    identity["tools"] = {name: inputs.digest(Path(environment["GOTOOLDIR"]) / name)["sha256"] for name in ("compile", "asm")}
    identity["go_binary_sha256"] = inputs.digest(Path(shutil.which("go")).resolve())["sha256"]
    cc, ndk_identity, conditions = android_target.product(repo, run)
    identity["ndk"] = ndk_identity
    target = {**base, "GOOS": "android", "GOARCH": "arm64", "CGO_ENABLED": "1", "CC": str(cc)}
    target_environment = json.loads(run(["go", "env", "-json", "GOOS", "GOARCH", "GOARM64", "CGO_ENABLED", "GOEXPERIMENT"], "target-environment", target)[0])
    identity["target_environment"] = target_environment
    package = "github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap"
    tags = "-tags=" + ",".join(conditions["tags"])
    closure = run(["go", "list", "-export", "-deps", "-json", tags, package], "closure", target)[0]
    closure_path = work / "closure.jsonl"
    closure_path.write_text(closure)
    packages = list(inputs.objects(closure))
    run(["go", "run", str(tools / "overlay/main.go"), str(repo), str(work)], "overlay")
    run(["go", "run", str(tools / "types/main.go"), str(closure_path), str(work / "types.json")], "types")
    flags = [
        f"-gcflags={package}=-asmhdr={work / 'unused-root-header.h'}",
        f"-gcflags={package}/sysmsg=-asmhdr={work / 'sysmsg.h'}",
    ]
    _, log = run(["go", "build", "-work", "-x", tags, f"-overlay={work / 'overlay.json'}", *flags, package], "compiler", target)
    actual_work = Path(re.search(r"^WORK=(.+)$", log, re.M)[1])
    # Packages with assembly override -asmhdr; read the compiler's final path.
    compiler = next(line for line in log.splitlines() if "/compile " in line and f" -p {package} " in line)
    actual_header = re.findall(r"-asmhdr(?:=| )(\S+)", compiler)[-1].replace("$WORK", str(actual_work))
    shutil.copyfile(actual_header, work / "systrap.h")
    model = emit.collect(json.loads((work / "types.json").read_text()), {key: emit.header(work / (key + ".h")) for key in ("sysmsg", "systrap")}, conditions)
    manifest = inputs.capture(repo, packages, tools, identity, conditions)
    output.mkdir(parents=True, exist_ok=True)
    inputs.write(output / "hosted_arm64.json", model)
    inputs.write(output / "hosted_arm64.sources.json", manifest)
    (output / "hosted_arm64.rs").write_text(emit.rust(model))
    (output / "hosted_arm64_sources.rs").write_text(emit.sources_rust(manifest))
    inputs.write(work / "outputs.json", {path.name: inputs.digest(path) for path in sorted(output.glob("hosted_arm64*"))})
    inputs.check(repo, manifest)
    print(f"Generated {len(model['types'])} types and {len(model['constants'])} constants; evidence: {work}")


if __name__ == "__main__":
    main()
