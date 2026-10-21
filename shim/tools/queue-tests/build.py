#!/usr/bin/env python3
"""Build a test-only Android peer using the unmodified Go queue and syscall ABI."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def objects(data):
    decoder = json.JSONDecoder()
    while data.strip():
        value, end = decoder.raw_decode(data.lstrip())
        yield value
        data = data.lstrip()[end:]


def compiler(repo):
    version = re.search(r"^ndkVersion=(.+)$", (repo / "gradle.properties").read_text(), re.M)[1].strip()
    sdk = os.environ.get("ANDROID_SDK_ROOT") or os.environ.get("ANDROID_HOME")
    if not sdk:
        local = repo / "local.properties"
        match = re.search(r"^sdk\.dir=(.+)$", local.read_text(), re.M) if local.is_file() else None
        sdk = match[1].strip() if match else str(Path.home() / "Library/Android/sdk")
    ndk = Path(sdk) / "ndk" / version
    properties = ndk / "source.properties"
    revision = re.search(r"^Pkg\.Revision\s*=\s*(.+)$", properties.read_text(), re.M)[1].strip()
    if revision != version:
        raise ValueError(f"NDK version mismatch: {revision} != {version}")
    prebuilt, = (path for path in (ndk / "toolchains/llvm/prebuilt").iterdir() if path.is_dir())
    cc = prebuilt / "bin/aarch64-linux-android26-clang"
    return cc, {"version": version, "android_api": 26, "cc": str(cc),
                "cc_sha256": digest(cc), "clang_sha256": digest((prebuilt / "bin/clang").resolve()),
                "source_properties_sha256": digest(properties)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    tools = Path(__file__).resolve().parent
    repo = tools.parents[2]
    report = args.report.resolve()
    report.mkdir(parents=True, exist_ok=True)
    replace = {str(repo / "core/pkg/sentry/platform/systrap" / ("zz_shim_queue_probe_" + path.name)): str(path)
               for path in sorted((tools / "overlay").glob("*.go"))}
    overlay = report / "overlay.json"
    overlay.write_text(json.dumps({"Replace": replace}, indent=2) + "\n")
    cc, ndk = compiler(repo)
    environment = os.environ.copy()
    environment.update({"GOOS": "android", "GOARCH": "arm64", "CGO_ENABLED": "1",
                        "GOFLAGS": "-buildvcs=false", "GOTOOLCHAIN": "local", "CC": str(cc),
                        "GOMODCACHE": str(repo / ".tools/gomodcache"), "GOCACHE": str(repo / ".tools/gocache")})
    commands = []

    def run(command, label):
        result = subprocess.run(command, cwd=repo / "core", env=environment, text=True,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
        (report / (label + ".log")).write_text(result.stdout + result.stderr)
        commands.append({"argv": command, "exit_code": result.returncode, "log": label + ".log"})
        (report / "commands.json").write_text(json.dumps(commands, indent=2) + "\n")
        if result.returncode:
            raise RuntimeError(f"{label} failed; see {report / (label + '.log')}")
        return result.stdout

    go_environment = json.loads(run(["go", "env", "-json"], "go-environment"))
    ndk["clang_version"] = run([str(cc), "--version"], "clang-version")
    entry = str(tools / "cmd/main.go")
    flags = ["-tags=rosetta_mobile_assets", f"-overlay={overlay}"]
    closure = run(["go", "list", "-deps", "-json", *flags, entry], "source-closure")
    files = {}
    kinds = ("GoFiles", "CgoFiles", "CFiles", "CXXFiles", "MFiles", "HFiles", "FFiles", "SFiles", "SysoFiles", "EmbedFiles")
    for package in objects(closure):
        directory = Path(package["Dir"])
        for kind in kinds:
            for name in package.get(kind, []):
                source = Path(name) if Path(name).is_absolute() else directory / name
                source = Path(replace.get(str(source), str(source)))
                files[str(source)] = digest(source)
    for source in [repo / "core/go.mod", repo / "core/go.sum", repo / "gradle.properties"]:
        files[str(source)] = digest(source)
    binary = report / "queue-probe"
    run(["go", "build", *flags, "-o", str(binary), entry], "build")
    tool_directory = Path(go_environment["GOTOOLDIR"])
    manifest = {
        "commands": commands, "go_environment": go_environment, "ndk": ndk,
        "go_binary_sha256": digest(Path(shutil.which("go")).resolve()),
        "go_tool_sha256": {name: digest(tool_directory / name) for name in ("compile", "asm", "link")},
        "source_sha256": {str(path.relative_to(repo)): digest(path) for path in sorted(tools.rglob("*")) if path.is_file()},
        "dependency_source_sha256": files,
        "binary": str(binary), "binary_sha256": digest(binary), "executed_on_device": False,
    }
    (report / "build.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(json.dumps({"binary": str(binary), "sha256": manifest["binary_sha256"]}))


if __name__ == "__main__":
    main()
