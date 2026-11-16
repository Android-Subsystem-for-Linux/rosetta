#!/usr/bin/env python3
"""Generate gVisor save/restore code for out-of-tree Sentry packages.

The `go` branch of gVisor ships pre-generated `*_state_autogen.go` files and
does not contain the generator. This module pins `tools/go_stateify` to the
fork's base release and reproduces the grouping of gVisor's `go_library` rule:
source files are split by the same special suffixes, and every group that
declares `+stateify savable` types gets one `<pkg><suffix>_state_autogen.go`.

    python3 tools/stateify/generate.py           regenerate
    python3 tools/stateify/generate.py --check   fail if a generated file is stale
"""

import argparse
import functools
import itertools
import os
from pathlib import Path
import subprocess
import sys
import tempfile

TOOLS = Path(__file__).resolve().parent
REPO = TOOLS.parents[1]

# Packages whose types are reachable from a saved Kernel. The systrap copy keeps
# upstream's generated files and is synchronized by tools/systrap-sync.sh.
PACKAGES = [
    "core/pkg/sentry/boot",
    "core/pkg/sentry/extensions/binfmt",
    "core/pkg/sentry/extensions/ntsync",
    "core/pkg/sentry/extensions/shim",
    "core/pkg/sentry/fsimpl/decorfs",
]

ANNOTATION = "+stateify savable"
STATE_PACKAGE = "gvisor.dev/gvisor/pkg/state"


def explode(tagset, suffixes):
    result = list(tagset) + list(suffixes)
    for t, s in itertools.product(tagset, suffixes):
        result += [t + s, s + t]
    return result


# tools/bazeldefs/tags.bzl at the fork's base release.
ARCHS = ["_386", "_aarch64", "_amd64", "_arm", "_arm64", "_arm64_4k", "_arm64_64k", "_mips",
         "_mips64", "_mips64le", "_mipsle", "_ppc64", "_ppc64le", "_riscv64", "_s390x",
         "_sparc64", "_x86", "_32bit", "_64bit"]
OSES = ["_linux", "_nonlinux"]
GENERIC = ["_impl", "_race", "_norace", "_unsafe", "_opts", "_testonly", "_custom"]
SUFFIXES = explode(explode(ARCHS, OSES), GENERIC)


def suffix_of(name):
    # Like calculate_sets in tools/defs.bzl, the last matching suffix wins.
    target = ""
    for suffix in SUFFIXES:
        if name.endswith(suffix + ".go"):
            target = suffix
    return target


# go_stateify ANDs the build constraints of all inputs. Upstream names every
# platform-specific file with a suffix; here files such as *_other.go carry the
# constraint only, so inputs are restricted to the product target.
TARGET = {"GOOS": "android", "GOARCH": "arm64", "CGO_ENABLED": "1"}


def target_sources(package):
    environment = os.environ | TARGET | {"GOTOOLCHAIN": "local", "GOFLAGS": "-mod=mod"}
    listed = subprocess.check_output(
        ["go", "list", "-f", '{{join .GoFiles "\\n"}}\n{{join .CgoFiles "\\n"}}', "."],
        cwd=package, env=environment, text=True)
    return set(listed.split())


def groups(package):
    # Generated files (state, ABI marshalling) are not inputs of the Bazel rule.
    built = target_sources(package)
    sources = sorted(p.name for p in package.glob("*.go")
                     if p.name in built and "_autogen" not in p.name)
    result = {}
    for name in sources:
        result.setdefault(suffix_of(name), []).append(name)
    return {suffix: names for suffix, names in result.items()
            if any(ANNOTATION in (package / name).read_text() for name in names)}


@functools.cache
def tool_binary(name):
    # `go -C` would also move the tool's working directory, which go_stateify
    # needs to be the package directory; build once and run the binary directly.
    environment = os.environ | {"GOTOOLCHAIN": "local"}
    return subprocess.check_output(["go", "tool", "-n", name], cwd=TOOLS, env=environment, text=True).strip()


def go_tool(name, *args, cwd):
    subprocess.run([tool_binary(name), *args], cwd=cwd, check=True)


def generate(package, output_dir):
    relative = package.relative_to(REPO).as_posix()
    outputs = {}
    for suffix, names in groups(package).items():
        name = f"{package.name}{suffix}_state_autogen.go"
        output = output_dir / name
        # go_stateify reads build constraints relative to the package directory.
        go_tool("go_stateify", f"-fullpkg={relative}", f"-statepkg={STATE_PACKAGE}",
                f"-output={output}", "--", *names, cwd=package)
        go_tool("goimports", "-w", str(output), cwd=package)
        outputs[name] = output.read_bytes()
    return outputs


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="compare instead of writing")
    args = parser.parse_args()
    stale = []
    for relative in PACKAGES:
        package = REPO / relative
        with tempfile.TemporaryDirectory() as scratch:
            expected = generate(package, Path(scratch))
        current = {p.name: p.read_bytes() for p in package.glob("*_state_autogen.go")}
        for name in sorted(current.keys() | expected.keys()):
            if current.get(name) == expected.get(name):
                continue
            path = package / name
            stale.append(path.relative_to(REPO).as_posix())
            if args.check:
                continue
            if name in expected:
                path.write_bytes(expected[name])
            else:
                path.unlink()
    if args.check and stale:
        print("stateify 生成文件过期，运行 python3 tools/stateify/generate.py:", *stale, sep="\n  ", file=sys.stderr)
        return 1
    for path in stale:
        print(f"updated {path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
