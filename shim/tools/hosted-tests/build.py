#!/usr/bin/env python3
"""Build the existing Go Sentry/Gofer with a test-only process/FD host adapter."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    tools = Path(__file__).resolve().parent
    repo = tools.parents[2]
    report = args.report.resolve()
    report.mkdir(parents=True, exist_ok=True)
    sdk = Path(os.environ.get("ANDROID_SDK_ROOT") or os.environ.get("ANDROID_HOME")
               or str(Path.home() / "Library/Android/sdk"))
    version = re.search(r"^ndkVersion=(.+)$", (repo / "gradle.properties").read_text(), re.M)[1]
    prebuilt, = (sdk / "ndk" / version / "toolchains/llvm/prebuilt").iterdir()
    environment = os.environ.copy()
    environment.update({
        "GOOS": "android", "GOARCH": "arm64", "CGO_ENABLED": "1",
        "GOFLAGS": "-buildvcs=false", "GOTOOLCHAIN": "local",
        "CC": str(prebuilt / "bin/aarch64-linux-android26-clang"),
        "GOMODCACHE": str(repo / ".tools/gomodcache"), "GOCACHE": str(repo / ".tools/gocache"),
    })
    sources = sorted((tools / "cmd").glob("*.go"))
    binary = report / "hosted-probe"
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
    patch_command = ["git", "diff", "HEAD", "--binary", "--", "core"]
    core_patch = subprocess.check_output(patch_command, cwd=repo)
    (report / "core.patch").write_bytes(core_patch)
    # Explicit same-directory .go files reuse core/go.mod. No overlay, new module,
    # source edits, or replacement for NewHosted/MapFile/Context/ELF is necessary.
    command = ["go", "build", "-o", str(binary), *map(str, sources)]
    with (report / "build.log").open("w") as log:
        result = subprocess.run(command, cwd=repo / "core", env=environment,
                                stdout=log, stderr=subprocess.STDOUT, check=False)
    manifest = {
        "argv": command, "exit_code": result.returncode,
        "environment": {key: environment[key] for key in ("GOOS", "GOARCH", "CGO_ENABLED", "CC", "GOFLAGS", "GOTOOLCHAIN")},
        "resources": "existing go:embed backend; no rosetta_mobile_assets tag",
        "source_sha256": {str(path.relative_to(repo)): digest(path) for path in sources},
        "core_go_mod_sha256": digest(repo / "core/go.mod"),
        "core_go_sum_sha256": digest(repo / "core/go.sum"),
        "repository_head": head,
        "core_dirty_patch_sha256": hashlib.sha256(core_patch).hexdigest(),
    }
    if result.returncode == 0:
        manifest.update(binary=str(binary), binary_sha256=digest(binary))
    (report / "build.json").write_text(json.dumps(manifest, indent=2) + "\n")
    if subprocess.check_output(patch_command, cwd=repo) != core_patch:
        raise SystemExit("core changed during the diagnostic build")
    if result.returncode:
        raise SystemExit(f"Go Hosted driver build failed; see {report / 'build.log'}")
    print(json.dumps({"binary": str(binary), "sha256": manifest["binary_sha256"]}))


if __name__ == "__main__":
    main()
