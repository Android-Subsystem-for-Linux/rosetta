"""Select the same Android NDK compiler and Go mode as the product."""

import os
from pathlib import Path
import re

import inputs


def product(repo, run):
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
        raise ValueError(f"NDK version mismatch: {version} != {revision}")
    prebuilts = sorted(path for path in (ndk / "toolchains/llvm/prebuilt").iterdir() if path.is_dir())
    if len(prebuilts) != 1:
        raise ValueError("expected exactly one installed NDK host prebuilt")
    prebuilt = prebuilts[0]
    compiler = prebuilt / "bin/aarch64-linux-android26-clang"
    clang = prebuilt / "bin/clang"
    version_text = run([str(compiler), "--version"], "clang-version")[0]
    identity = {
        "version": version,
        "android_api": 26,
        "host_prebuilt": prebuilt.name,
        "cc": compiler.relative_to(ndk).as_posix(),
        "cc_sha256": inputs.digest(compiler)["sha256"],
        "clang_sha256": inputs.digest(clang.resolve())["sha256"],
        "clang_version": version_text.replace(str(ndk), "<NDK>"),
        "source_properties_sha256": inputs.digest(properties)["sha256"],
    }
    conditions = {"goos": "android", "goarch": "arm64", "cgo_enabled": True,
                  "android_api": 26, "ndk_version": version, "tags": ["rosetta_mobile_assets"]}
    return compiler, identity, conditions
