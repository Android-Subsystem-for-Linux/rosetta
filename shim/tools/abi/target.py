"""Select the same Android NDK compiler and Go mode as the product."""

from pathlib import Path
import re
import sys

import inputs

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import android_toolchain


def product(repo, run):
    version = android_toolchain.version(repo)
    ndk = android_toolchain.ndk_dir(repo)
    properties = ndk / "source.properties"
    revision = re.search(r"^Pkg\.Revision\s*=\s*(.+)$", properties.read_text(), re.M)[1].strip()
    if revision != version:
        raise ValueError(f"NDK version mismatch: {version} != {revision}")
    prebuilt = android_toolchain.prebuilt(repo)
    compiler = android_toolchain.compiler(repo)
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
