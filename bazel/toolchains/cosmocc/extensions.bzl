"""Bzlmod extension to provision pinned Cosmopolitan Libc (cosmocc) C/C++ toolchains."""

def _wrapper_script(target_rel, use_sh_for_ape = False):
    if use_sh_for_ape:
        return """#!/bin/sh
set -eu
WRAP_DIR=$(dirname -- "$0")
DIR=$(dirname -- "$WRAP_DIR")
exec /bin/sh "$DIR/{target}" "$@"
""".format(target = target_rel)
    return """#!/bin/sh
set -eu
WRAP_DIR=$(dirname -- "$0")
DIR=$(dirname -- "$WRAP_DIR")
ABS_DIR=$(CDPATH= cd -P -- "$DIR" && pwd)
# Ensure cosmocc resolves its sibling binaries regardless of Bazel sandbox PATH.
export PATH="$ABS_DIR/bin:/usr/bin:/bin"
exec "$DIR/{target}" "$@"
""".format(target = target_rel)

def _cc_wrapper_script(arch, is_cxx):
    # cosmocc automatically produces an APE if output lacks `.elf` or `.o`; Bazel rules pass
    # `-o <path>` directly, so devtools targets use `.elf` suffix while intermediate `.o` files work as-is.
    # Normalize absolute `$ABS_DIR/` paths emitted by cosmocc's internal `-isystem` back to relative
    # `$DIR/` in `.d` depfiles so Bazel header inclusion validation succeeds identically on local
    # sandboxes and remote RBE containers (e.g. `/buildbuddy-execroot/...`).
    # For the primary `gcc` tool_path, dispatch `.c`/`.s`/`.S` compile actions to cosmo-cc and
    # C++ compile or executable link actions to cosmo-c++ so C compiles cleanly and C++ links libcxx.
    if is_cxx:
        return """#!/bin/sh
set -eu
WRAP_DIR=$(dirname -- "$0")
DIR=$(dirname -- "$WRAP_DIR")
ABS_DIR=$(CDPATH= cd -P -- "$DIR" && pwd)
LOGICAL_PWD=$(pwd -L)
PHYSICAL_PWD=$(pwd -P)
export PATH="$ABS_DIR/bin:/usr/bin:/bin"
depfile=""
next_mf=0
for arg in "$@"; do
  if [ "$next_mf" = "1" ]; then
    depfile="$arg"
    next_mf=0
  else
    case "$arg" in
      -MF) next_mf=1 ;;
      -MF*) depfile=${{arg#-MF}} ;;
    esac
  fi
done
"$DIR/bin/{arch}-unknown-cosmo-c++" -ffile-prefix-map="$DIR"=/cosmocc -fdebug-prefix-map="$DIR"=/cosmocc -ffile-prefix-map="$ABS_DIR"=/cosmocc -fdebug-prefix-map="$ABS_DIR"=/cosmocc "$@"
if [ -n "$depfile" ] && [ -f "$depfile" ]; then
  sed -e "s|$ABS_DIR/|$DIR/|g" -e "s|$LOGICAL_PWD/||g" -e "s|$PHYSICAL_PWD/||g" "$depfile" > "$depfile.tmp" && mv "$depfile.tmp" "$depfile"
fi
""".format(arch = arch)
    return """#!/bin/sh
set -eu
WRAP_DIR=$(dirname -- "$0")
DIR=$(dirname -- "$WRAP_DIR")
ABS_DIR=$(CDPATH= cd -P -- "$DIR" && pwd)
LOGICAL_PWD=$(pwd -L)
PHYSICAL_PWD=$(pwd -P)
export PATH="$ABS_DIR/bin:/usr/bin:/bin"
TOOL="bin/{arch}-unknown-cosmo-c++"
is_compile=0
has_c_src=0
has_cxx_src=0
param_out=""
depfile=""
next_mf=0
for arg in "$@"; do
  if [ "$next_mf" = "1" ]; then
    depfile="$arg"
    next_mf=0
    continue
  fi
  case "$arg" in
    -c|-S|-E) is_compile=1 ;;
    *.c|*.s|*.S) has_c_src=1 ;;
    *.cc|*.cpp|*.cxx|*.C) has_cxx_src=1 ;;
    -MF) next_mf=1 ;;
    -MF*) depfile=${{arg#-MF}} ;;
    @*)
      pfile=${{arg#@}}
      if [ -f "$pfile" ]; then
        next_o=0
        pnext_mf=0
        while IFS= read -r line || [ -n "$line" ]; do
          if [ "$next_o" = "1" ]; then
            param_out="$line"
            next_o=0
          elif [ "$pnext_mf" = "1" ]; then
            depfile="$line"
            pnext_mf=0
          elif [ "$line" = "-o" ]; then
            next_o=1
          elif [ "$line" = "-MF" ]; then
            pnext_mf=1
          fi
        done < "$pfile"
      fi
      ;;
  esac
done
if [ "$is_compile" = "1" ] && [ "$has_c_src" = "1" ] && [ "$has_cxx_src" = "0" ]; then
  TOOL="bin/{arch}-unknown-cosmo-cc"
fi
"$DIR/$TOOL" -ffile-prefix-map="$DIR"=/cosmocc -fdebug-prefix-map="$DIR"=/cosmocc -ffile-prefix-map="$ABS_DIR"=/cosmocc -fdebug-prefix-map="$ABS_DIR"=/cosmocc "$@"
if [ -n "$depfile" ] && [ -f "$depfile" ]; then
  sed -e "s|$ABS_DIR/|$DIR/|g" -e "s|$LOGICAL_PWD/||g" -e "s|$PHYSICAL_PWD/||g" "$depfile" > "$depfile.tmp" && mv "$depfile.tmp" "$depfile"
fi
if [ "$is_compile" = "0" ] && [ -n "$param_out" ] && [ -f "$param_out" ]; then
  /bin/sh "$DIR/bin/fixupobj" "$param_out"
fi
""".format(arch = arch)

def _cosmocc_repo_impl(rctx):
    rctx.download_and_extract(
        url = rctx.attr.url,
        sha256 = rctx.attr.sha256,
    )

    for arch in ("x86_64", "aarch64"):
        rctx.file("wrappers/{}-cc".format(arch), _cc_wrapper_script(arch, False), executable = True)
        rctx.file("wrappers/{}-c++".format(arch), _cc_wrapper_script(arch, True), executable = True)
        # Underlying binutils tools in cosmocc are APE binaries; invoke via /bin/sh on POSIX hosts.
        rctx.file("wrappers/{}-ld".format(arch), _wrapper_script("bin/{}-linux-cosmo-ld".format(arch), True), executable = True)
        rctx.file("wrappers/{}-ar".format(arch), _wrapper_script("bin/{}-linux-cosmo-ar".format(arch), True), executable = True)
        rctx.file("wrappers/{}-ranlib".format(arch), _wrapper_script("bin/{}-linux-cosmo-ranlib".format(arch), True), executable = True)
        rctx.file("wrappers/{}-nm".format(arch), _wrapper_script("bin/{}-linux-cosmo-nm".format(arch), True), executable = True)
        rctx.file("wrappers/{}-objcopy".format(arch), _wrapper_script("bin/{}-linux-cosmo-objcopy".format(arch), True), executable = True)
        rctx.file("wrappers/{}-objdump".format(arch), _wrapper_script("bin/{}-linux-cosmo-objdump".format(arch), True), executable = True)
        rctx.file("wrappers/{}-strip".format(arch), _wrapper_script("bin/{}-linux-cosmo-strip".format(arch), True), executable = True)

    rctx.file(
        "BUILD.bazel",
        content = """load("@rules_cc//cc:defs.bzl", "cc_toolchain")
load("{config_label}", "cosmocc_toolchain_config")

package(default_visibility = ["//visibility:public"])

exports_files([
    "bin/apelink",
    "bin/pecheck",
    "bin/ape-x86_64.elf",
    "bin/ape-aarch64.elf",
    "bin/ape-m1.c",
])

filegroup(
    name = "all_files",
    srcs = glob(["**"], exclude = ["BUILD.bazel", "WORKSPACE", "WORKSPACE.bazel", "REPO.bazel"]),
)

filegroup(
    name = "empty",
    srcs = [],
)

[
    (
        cosmocc_toolchain_config(
            name = "cosmocc_" + arch + "_config",
            arch = arch,
            repo_abs_path = "{repo_abs}",
        ),
        cc_toolchain(
            name = "cc_toolchain_" + arch,
            all_files = ":all_files",
            ar_files = ":all_files",
            as_files = ":all_files",
            compiler_files = ":all_files",
            dwp_files = ":empty",
            linker_files = ":all_files",
            objcopy_files = ":all_files",
            strip_files = ":all_files",
            toolchain_config = ":cosmocc_" + arch + "_config",
            toolchain_identifier = "cosmocc-" + arch,
        ),
        toolchain(
            name = "toolchain_" + arch,
            target_compatible_with = [
                "@platforms//os:linux",
                "@platforms//cpu:" + arch,
                "{cosmo_constraint}",
            ],
            toolchain = ":cc_toolchain_" + arch,
            toolchain_type = "@bazel_tools//tools/cpp:toolchain_type",
        ),
    )
    for arch in ("x86_64", "aarch64")
]
""".format(
            config_label = str(rctx.attr._config_bzl),
            cosmo_constraint = str(rctx.attr._cosmo_constraint),
            repo_abs = str(rctx.path(".")),
        ),
        executable = False,
    )

_cosmocc_repo = repository_rule(
    implementation = _cosmocc_repo_impl,
    attrs = {
        "url": attr.string(mandatory = True),
        "sha256": attr.string(mandatory = True),
        "_config_bzl": attr.label(default = Label("//bazel/toolchains/cosmocc:cc_toolchain_config.bzl")),
        "_cosmo_constraint": attr.label(default = Label("//bazel/platforms:cosmo")),
    },
)

def _cosmocc_ext_impl(mctx):
    facts = {}
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        for tag in mod.tags.toolchain:
            url = "https://github.com/jart/cosmopolitan/releases/download/{v}/cosmocc-{v}.zip".format(
                v = tag.version,
            )
            sha256 = mctx.facts.get(url)
            if not sha256:
                res = mctx.download(url = url, output = "_cosmocc_{}.zip".format(tag.version))
                sha256 = res.sha256
            facts[url] = sha256
            _cosmocc_repo(
                name = tag.name,
                url = url,
                sha256 = sha256,
            )
    return mctx.extension_metadata(reproducible = True, facts = facts)

cosmocc = module_extension(
    implementation = _cosmocc_ext_impl,
    tag_classes = {
        "toolchain": tag_class(attrs = {
            "name": attr.string(default = "cosmocc"),
            "version": attr.string(mandatory = True),
        }),
    },
)
