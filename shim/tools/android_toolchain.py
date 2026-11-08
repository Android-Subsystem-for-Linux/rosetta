"""Android SDK/NDK 定位的公共实现；构建脚本只经这里取得编译器。

与 android-toolchain.sh 相同的查找顺序：ANDROID_SDK_ROOT/ANDROID_HOME、
local.properties 的 sdk.dir，最后是 macOS 的默认位置；NDK 版本只取自
gradle.properties。
"""

import os
import re
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent


def sdk_dir(repo=REPO):
    sdk = os.environ.get("ANDROID_SDK_ROOT") or os.environ.get("ANDROID_HOME")
    if sdk:
        return Path(sdk)
    local = Path(repo) / "local.properties"
    match = re.search(r"^sdk\.dir=(.+)$", local.read_text(), re.M) if local.is_file() else None
    return Path(match[1].strip()) if match else Path.home() / "Library/Android/sdk"


def version(repo=REPO):
    return re.search(r"^ndkVersion=(.+)$", (Path(repo) / "gradle.properties").read_text(), re.M)[1].strip()


def ndk_dir(repo=REPO):
    if root := os.environ.get("ANDROID_NDK_ROOT"):
        return Path(root)
    return sdk_dir(repo) / "ndk" / version(repo)


def prebuilt(repo=REPO):
    candidates = sorted(path for path in (ndk_dir(repo) / "toolchains/llvm/prebuilt").iterdir() if path.is_dir())
    if len(candidates) != 1:
        raise ValueError(f"expected exactly one NDK host prebuilt in {ndk_dir(repo)}")
    return candidates[0]


def compiler(repo=REPO):
    return prebuilt(repo) / "bin/aarch64-linux-android26-clang"
