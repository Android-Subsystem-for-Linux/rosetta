#!/usr/bin/env python3
"""Build a test-only Android peer using the current, unmodified Go syscallThread."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    tools = Path(__file__).resolve().parent
    repo = tools.parents[2]
    report = args.report.resolve()
    report.mkdir(parents=True, exist_ok=True)
    replace = {}
    for source in sorted((tools / "overlay").glob("*.go")):
        virtual = repo / "core/pkg/sentry/platform/systrap" / ("zz_shim_probe_" + source.name)
        replace[str(virtual)] = str(source)
    overlay = report / "overlay.json"
    overlay.write_text(json.dumps({"Replace": replace}, indent=2) + "\n")
    sdk = Path(os.environ.get("ANDROID_SDK_ROOT", os.environ.get("ANDROID_HOME", str(Path.home() / "Library/Android/sdk"))))
    version = re.search(r"^ndkVersion=(.+)$", (repo / "gradle.properties").read_text(), re.M)[1]
    prebuilt, = (sdk / "ndk" / version / "toolchains/llvm/prebuilt").iterdir()
    environment = os.environ.copy()
    environment.update({
        "GOOS": "android", "GOARCH": "arm64", "CGO_ENABLED": "1",
        "GOFLAGS": "-buildvcs=false", "GOTOOLCHAIN": "local",
        "CC": str(prebuilt / "bin/aarch64-linux-android26-clang"),
        "GOMODCACHE": str(repo / ".tools/gomodcache"),
        "GOCACHE": str(repo / ".tools/gocache"),
    })
    binary = report / "syscall-probe"
    command = ["go", "build", "-tags=rosetta_mobile_assets", f"-overlay={overlay}", "-o", str(binary), str(tools / "cmd/main.go")]
    with (report / "build.log").open("w") as log:
        result = subprocess.run(command, cwd=repo / "core", env=environment, stdout=log, stderr=subprocess.STDOUT, check=False)
    manifest = {
        "argv": command,
        "environment": {key: environment[key] for key in ("GOOS", "GOARCH", "CGO_ENABLED", "CC", "GOFLAGS", "GOTOOLCHAIN")},
        "exit_code": result.returncode,
        "tags": ["rosetta_mobile_assets"],
        "source_sha256": {str(path.relative_to(repo)): hashlib.sha256(path.read_bytes()).hexdigest() for path in sorted(tools.rglob("*")) if path.is_file()},
        "protocol_source_sha256": {path: hashlib.sha256((repo / path).read_bytes()).hexdigest() for path in (
            "core/pkg/sentry/platform/systrap/syscall_thread.go",
            "core/pkg/sentry/platform/systrap/syscall_thread_defs.go",
            "core/pkg/sentry/platform/systrap/syscall_thread_unsafe.go",
            "core/pkg/sentry/platform/systrap/stubhost_arm64.go",
        )},
    }
    if result.returncode == 0:
        manifest["binary"] = str(binary)
        manifest["binary_sha256"] = hashlib.sha256(binary.read_bytes()).hexdigest()
    (report / "build.json").write_text(json.dumps(manifest, indent=2) + "\n")
    if result.returncode:
        raise SystemExit(f"Go syscall peer build failed; see {report / 'build.log'}")
    print(json.dumps({"binary": str(binary), "sha256": manifest["binary_sha256"]}))


if __name__ == "__main__":
    main()
