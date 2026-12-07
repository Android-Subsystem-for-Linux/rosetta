"""Verifies SHA-1 and extracts only the slim Linux x86_64 LLVM prebuilt tree from an Android NDK zip."""

import fnmatch
import hashlib
import os
import shutil
import stat
import sys
import zipfile

MARKER = "/toolchains/llvm/prebuilt/linux-x86_64/"

EXCLUDED_PREFIXES = (
    "musl/",
    "python3/",
    "lib/aarch64-unknown-linux-musl/",
    "lib/arm-unknown-linux-musleabihf/",
    "lib/i386-unknown-linux-gnu/",
    "lib/i686-unknown-linux-musl/",
    "lib/i686-w64-windows-gnu/",
    "lib/x86_64-unknown-linux-musl/",
    "lib/x86_64-w64-windows-gnu/",
    "lib/libear/",
    "lib/libscanbuild/",
    "lib/python3/",
    "lib64/libear/",
    "lib64/libscanbuild/",
    "lib64/python3/",
    "sysroot/usr/lib/arm-linux-androideabi/",
    "sysroot/usr/lib/i686-linux-android/",
    "sysroot/usr/lib/x86_64-linux-android/",
    "sysroot/usr/lib/riscv64-linux-android/",
)

EXCLUDED_GLOBS = (
    "bin/clang-check*",
    "bin/clang-tidy*",
    "bin/clangd*",
    "bin/clang-scan-deps*",
    "bin/clang-cl*",
    "bin/git-clang-format*",
    "bin/llvm-bolt*",
    "bin/perf2bolt*",
    "bin/merge-fdata*",
    "bin/dsymutil*",
    "bin/llvm-dwp*",
    "bin/llvm-dwarfdump*",
    "bin/llvm-cfi-verify*",
    "bin/sancov*",
    "bin/sanstats*",
    "bin/llvm-ml*",
    "bin/llvm-lipo*",
    "bin/llvm-profdata*",
    "bin/llvm-cov*",
    "bin/llvm-cxxfilt*",
    "bin/llvm-dis*",
    "bin/llvm-as*",
    "bin/llvm-ifs*",
    "bin/llvm-link*",
    "bin/llvm-mca*",
    "bin/llvm-modextract*",
    "bin/llvm-rc*",
    "bin/llvm-lib*",
    "bin/llvm-dlltool*",
    "bin/llvm-size*",
    "bin/llvm-strings*",
    "bin/llvm-symbolizer*",
    "bin/llvm-windres*",
    "bin/llvm-addr2line*",
    "bin/llvm-config*",
    "bin/lldb*",
    "bin/wasm-ld*",
    "bin/ld64.lld*",
    "bin/lld-link*",
    "bin/yasm*",
    "bin/scan-build*",
    "bin/scan-view*",
    "bin/*-linux-android*-clang*",
    "bin/*-linux-androideabi*-clang*",
    "lib/python3.*",
    "lib/python3.*/*",
    "lib/liblldb*",
    "lib/libclang-cpp*",
    "lib/libClangd*",
    "lib/libpython*",
    "lib/LLVMPolly*",
    "lib/libsimpleperf*",
    "lib64/python3.*",
    "lib64/python3.*/*",
    "lib64/liblldb*",
    "lib64/libclang-cpp*",
    "lib64/libClangd*",
    "lib64/libpython*",
    "lib64/LLVMPolly*",
    "lib64/libsimpleperf*",
    "lib/clang/*/lib/linux/arm/*",
    "lib/clang/*/lib/linux/i386/*",
    "lib/clang/*/lib/linux/riscv64/*",
    "lib/clang/*/lib/linux/*-arm-*",
    "lib/clang/*/lib/linux/*-i686-*",
    "lib/clang/*/lib/linux/*-riscv64-*",
    "lib64/clang/*/lib/linux/arm/*",
    "lib64/clang/*/lib/linux/i386/*",
    "lib64/clang/*/lib/linux/riscv64/*",
    "lib64/clang/*/lib/linux/*-arm-*",
    "lib64/clang/*/lib/linux/*-i686-*",
    "lib64/clang/*/lib/linux/*-riscv64-*",
)

EXCLUDED_BASENAME_GLOBS = (
    "libclang_rt.asan*",
    "libclang_rt.tsan*",
    "libclang_rt.hwasan*",
    "libclang_rt.lsan*",
    "libclang_rt.ubsan*",
    "libclang_rt.fuzzer*",
    "libclang_rt.profile*",
    "libclang_rt.xray*",
    "libclang_rt.orc*",
    "libclang_rt.scudo*",
    "libclang_rt.cfi*",
    "libclang_rt.stats*",
    "libclang_rt.safestack*",
    "libclang_rt.dd*",
    "libclang_rt.memprof*",
    "libclang_rt.ctx_profile*",
    "lldb-server*",
    "libFuzzer*",
    "libomp*",
)


def is_excluded(rel: str) -> bool:
    for prefix in EXCLUDED_PREFIXES:
        if rel.startswith(prefix):
            return True
    if rel.startswith("sysroot/usr/lib/aarch64-linux-android/"):
        parts = rel.split("/")
        if len(parts) >= 5 and parts[4].isdigit() and parts[4] != "29":
            return True
    for pat in EXCLUDED_GLOBS:
        if fnmatch.fnmatch(rel, pat):
            return True
    base = os.path.basename(rel)
    if "/clang/" in rel and "/lib/linux/" in rel:
        for pat in EXCLUDED_BASENAME_GLOBS:
            if fnmatch.fnmatch(base, pat):
                return True
    return False


def verify_sha1(path: str, expected: str) -> None:
    h = hashlib.sha1()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
    actual = h.hexdigest().lower()
    if actual != expected.lower():
        raise RuntimeError(
            f"SHA-1 mismatch for {path}: expected {expected.lower()}, got {actual}"
        )


def materialize_symlink_fallback(dst: str, target: str) -> None:
    resolved = os.path.normpath(os.path.join(os.path.dirname(dst), target))
    if not os.path.exists(resolved):
        raise RuntimeError(f"Broken symlink fallback {dst} -> {target} ({resolved})")
    if os.path.isdir(resolved):
        shutil.copytree(resolved, dst)
    else:
        shutil.copy2(resolved, dst)


def main() -> None:
    zip_path, expected_sha1, out_dir = sys.argv[1:4]
    verify_sha1(zip_path, expected_sha1)

    os.makedirs(out_dir, exist_ok=True)
    deferred_symlinks = []
    extracted = 0

    with zipfile.ZipFile(zip_path, "r") as zf:
        for info in zf.infolist():
            name = info.filename
            idx = name.find(MARKER)
            if idx < 0:
                continue
            rel = name[idx + len(MARKER) :]
            if not rel or rel.endswith("/") or is_excluded(rel):
                continue

            dst = os.path.join(out_dir, *rel.split("/"))
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            unix_mode = info.external_attr >> 16

            if stat.S_ISLNK(unix_mode):
                target = zf.read(info).decode("utf-8")
                deferred_symlinks.append((dst, target))
                continue

            with zf.open(info, "r") as src, open(dst, "wb") as out:
                shutil.copyfileobj(src, out, length=1 << 20)
            perm = stat.S_IMODE(unix_mode)
            if perm:
                os.chmod(dst, perm)
            extracted += 1

    # Materialize symlinks after regular files exist (with copy fallback for Windows without symlink privilege).
    pending = deferred_symlinks
    for _ in range(4):
        next_pending = []
        for dst, target in pending:
            if os.path.lexists(dst):
                os.unlink(dst)
            try:
                os.symlink(target, dst)
            except OSError:
                resolved = os.path.normpath(os.path.join(os.path.dirname(dst), target))
                if os.path.exists(resolved):
                    materialize_symlink_fallback(dst, target)
                else:
                    next_pending.append((dst, target))
        pending = next_pending
        if not pending:
            break
    if pending:
        raise RuntimeError(f"Unresolved symlinks during NDK extraction: {pending[:5]}")

    if extracted == 0:
        raise RuntimeError(f"No linux-x86_64 prebuilt files found in {zip_path}")


if __name__ == "__main__":
    main()
