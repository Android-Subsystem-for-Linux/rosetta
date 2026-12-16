"""Bzlmod extension exposing unmodified upstream gVisor syscall tests to the root Bazel graph."""

_COMPAT_SYS_MOUNT_H = """#pragma once
#include_next <sys/mount.h>
#if defined(__cplusplus) && defined(MS_BIND) && defined(MS_REC)
/* glibc 2.44 marks MS_NOUSER as 1U << 31, promoting the anonymous mount-flag
 * enum to unsigned int; restore signed int type expected by upstream mount.cc. */
#undef MS_BIND
#undef MS_REC
#define MS_BIND 4096
#define MS_REC 16384
#endif
"""

_TOOLS_BUILD_BAZEL = '''load("@rules_cc//cc:defs.bzl", "cc_library")

package(default_visibility = ["//visibility:public"])

cc_library(
    name = "compat_headers",
    hdrs = ["compat_inc/sys/mount.h"],
)
'''

_TOOLS_ARCH_BZL = '''"""Architecture select shim for upstream gVisor syscall test BUILD files."""

def select_arch(amd64 = None, arm64 = None, riscv64 = None, default = None, **kwargs):
    values = {}
    if amd64 != None:
        values["@platforms//cpu:x86_64"] = amd64
    if arm64 != None:
        values["@platforms//cpu:aarch64"] = arm64
    if riscv64 != None:
        values["@platforms//cpu:riscv64"] = riscv64
    if default != None:
        values["//conditions:default"] = default
    return select(values, **kwargs)
'''

_TOOLS_DEFS_BZL = '''"""Thin Bazel macro shims allowing upstream gVisor syscall test BUILD files to build directly."""

load("@io_bazel_rules_go//go:def.bzl", _go_binary = "go_binary", _go_library = "go_library", _go_test = "go_test")
load("@rules_cc//cc:action_names.bzl", "ACTION_NAMES")
load("@rules_cc//cc:defs.bzl", _cc_binary = "cc_binary", _cc_library = "cc_library", _cc_test = "cc_test")
load("@rules_cc//cc:find_cc_toolchain.bzl", "find_cc_toolchain", "use_cc_toolchain")
load("@rules_cc//cc/common:cc_common.bzl", "cc_common")
load("//:_upstream_meta.bzl", "MORE_SHARDS", "MOST_SHARDS")

more_shards = MORE_SHARDS
most_shards = MOST_SHARDS

cc_toolchain = "@bazel_tools//tools/cpp:toolchain_type"
gbenchmark = "@com_google_benchmark//:benchmark"
gbenchmark_internal = "@com_google_benchmark//:benchmark"

# Upstream Go packages kept local inside @gvisor_upstream_tests; all other //pkg/* and //runsc/*
# packages resolve to the workspace's @dev_gvisor_gvisor repo.
_LOCAL_GO_PKGS = (
    "//pkg/gvisordetect",
    "//pkg/test/testutil",
)

_COMMON_COPTS = [
    "-Iexternal/@@REPO_NAME@@/tools/compat_inc",
    "-fno-exceptions",
    "-Wno-unused-function",
    "-Wno-unused-variable",
    "-Wno-unused-const-variable",
    "-Wno-unused-but-set-variable",
    "-Wno-deprecated-declarations",
    "-Wno-sign-compare",
    "-Wno-missing-field-initializers",
    "-Wno-vla-cxx-extension",
]

_COMMON_LINKOPTS = [
    "-Wl,--as-needed",
    "-lc++",
    "-lc++abi",
    "-lunwind",
    "-Wl,--no-as-needed",
    "-lm",
    "-lpthread",
    "-ldl",
]

def select_gtest():
    return ["@com_google_googletest//:gtest"]

def select_system(linux = ["__linux__"], darwin = [], **_kwargs):
    return select({
        "@bazel_tools//src/conditions:darwin": darwin,
        "//conditions:default": linux,
    })

def coreutil():
    return []

def default_net_util():
    return []

def _dedupe_list(items):
    if type(items) != "list":
        return items
    seen = {}
    out = []
    for item in items:
        if item not in seen:
            seen[item] = True
            out.append(item)
    return out

def _prepend_copts(kwargs):
    existing = kwargs.get("copts")
    if existing == None:
        kwargs["copts"] = list(_COMMON_COPTS)
    else:
        kwargs["copts"] = list(_COMMON_COPTS) + existing

def _add_compat_dep(kwargs):
    deps = kwargs.get("deps")
    if deps == None:
        kwargs["deps"] = ["//tools:compat_headers"]
    elif type(deps) == "list":
        kwargs["deps"] = _dedupe_list(deps + ["//tools:compat_headers"])
    else:
        kwargs["deps"] = deps + ["//tools:compat_headers"]

def cc_library(**kwargs):
    _add_compat_dep(kwargs)
    _prepend_copts(kwargs)
    _cc_library(**kwargs)

def cc_binary(name, static = False, tcmalloc = False, **kwargs):
    _ = tcmalloc
    _add_compat_dep(kwargs)
    _prepend_copts(kwargs)
    extra_link = list(_COMMON_LINKOPTS)
    if static:
        extra_link = [
            "-static",
            "-lc++",
            "-lc++abi",
            "-lunwind",
            "-lm",
            "-Wl,--whole-archive",
            "-lpthread",
            "-Wl,--no-whole-archive",
            "-ldl",
        ]
    existing_link = kwargs.get("linkopts")
    if existing_link == None:
        kwargs["linkopts"] = extra_link
    else:
        kwargs["linkopts"] = existing_link + extra_link
    _cc_binary(name = name, **kwargs)

def cc_test(**kwargs):
    if "deps" in kwargs:
        kwargs["deps"] = _dedupe_list(kwargs["deps"])
    _prepend_copts(kwargs)
    existing_link = kwargs.get("linkopts")
    if existing_link == None:
        kwargs["linkopts"] = list(_COMMON_LINKOPTS)
    else:
        kwargs["linkopts"] = existing_link + list(_COMMON_LINKOPTS)
    _cc_test(**kwargs)

def _cc_flags_supplier_impl(ctx):
    cc_tc = find_cc_toolchain(ctx)
    feature_cfg = cc_common.configure_features(
        ctx = ctx,
        cc_toolchain = cc_tc,
        requested_features = ctx.features,
        unsupported_features = ctx.disabled_features,
    )
    vars = cc_common.create_compile_variables(
        feature_configuration = feature_cfg,
        cc_toolchain = cc_tc,
        user_compile_flags = [],
    )
    flags = list(cc_common.get_memory_inefficient_command_line(
        feature_configuration = feature_cfg,
        action_name = ACTION_NAMES.c_compile,
        variables = vars,
    ))
    flags.extend(["-fuse-ld=lld", "-I" + ctx.label.workspace_root])
    return [platform_common.TemplateVariableInfo({
        "CC_FLAGS": " ".join(flags),
    })]

cc_flags_supplier = rule(
    implementation = _cc_flags_supplier_impl,
    toolchains = use_cc_toolchain(),
    fragments = ["cpp"],
)

def _remap_go_dep(dep):
    if not dep.startswith("//"):
        return dep
    for local in _LOCAL_GO_PKGS:
        if dep == local or dep.startswith(local + ":"):
            return dep
    if dep.startswith("//pkg/") or dep.startswith("//runsc/"):
        return "@dev_gvisor_gvisor" + dep
    return dep

def _remap_go_deps(kwargs):
    if "deps" in kwargs and type(kwargs["deps"]) == "list":
        kwargs["deps"] = [_remap_go_dep(d) for d in kwargs["deps"]]

def go_library(**kwargs):
    _remap_go_deps(kwargs)
    kwargs["visibility"] = ["//visibility:public"]
    _go_library(**kwargs)

def go_binary(static = False, **kwargs):
    _remap_go_deps(kwargs)
    kwargs["visibility"] = ["//visibility:public"]
    if static:
        kwargs["pure"] = "on"
        kwargs["static"] = "on"
    _go_binary(**kwargs)

def go_test(**kwargs):
    _remap_go_deps(kwargs)
    _go_test(**kwargs)
'''

_TEST_RUNNER_DEFS_BZL = '''"""Syscall test policy collector replacing upstream test/runner/defs.bzl."""

load(
    "//:_upstream_meta.bzl",
    "BAZEL_VERSION",
    "BINARY_TARGETS",
    "COMMIT",
    "DECLARATION_LINES",
    "DEFAULT_ADD_DIRECTFS",
    "DEFAULT_NFTABLES",
    "DEFAULT_ONE_SANDBOX",
    "DEFAULT_OVERLAY",
    "DEFAULT_SHARD_COUNT",
    "DEFAULT_SIZE",
    "DEFAULT_TIMEOUT",
    "RELEASE",
    "SOURCE_SHA256",
)

_BAZEL_TIMEOUTS = {
    "short": 60,
    "moderate": 300,
    "long": 900,
    "eternal": 3600,
}

_SIZE_TIMEOUTS = {
    "small": "short",
    "medium": "moderate",
    "large": "long",
    "enormous": "eternal",
}

SyscallPolicyInfo = provider(
    doc = "Resolved execution policy for one upstream syscall_test declaration.",
    fields = {
        "target": "Binary target name.",
        "policy": "Dict matching frozen targetPolicy JSON schema.",
    },
)

def _syscall_test_policy_impl(ctx):
    return [SyscallPolicyInfo(
        target = ctx.attr.target,
        policy = {
            "label": ctx.attr.policy_label,
            "declaration": ctx.attr.declaration,
            "size": ctx.attr.test_size,
            "timeout": ctx.attr.test_timeout,
            "timeout_explicit": ctx.attr.timeout_explicit,
            "timeout_seconds": ctx.attr.timeout_seconds,
            "shard_count": ctx.attr.shard_count,
            "one_sandbox": ctx.attr.one_sandbox,
            "budget_source": "upstream",
        },
    )]

_syscall_test_policy = rule(
    implementation = _syscall_test_policy_impl,
    attrs = {
        "target": attr.string(mandatory = True),
        "policy_label": attr.string(mandatory = True),
        "declaration": attr.string(mandatory = True),
        "test_size": attr.string(mandatory = True),
        "test_timeout": attr.string(mandatory = True),
        "timeout_explicit": attr.bool(mandatory = True),
        "timeout_seconds": attr.int(mandatory = True),
        "shard_count": attr.int(mandatory = True),
        "one_sandbox": attr.bool(mandatory = True),
    },
)

def syscall_test(
        test,
        use_tmpfs = False,
        add_fusefs = False,
        add_overlay = False,
        add_host_uds = False,
        add_host_connector = False,
        add_host_fifo = False,
        add_host_tty = False,
        add_hostinet = False,
        add_directfs = DEFAULT_ADD_DIRECTFS,
        one_sandbox = DEFAULT_ONE_SANDBOX,
        iouring = False,
        allow_native = True,
        leak_check = True,
        debug = None,
        container = None,
        tags = None,
        save = None,
        size = DEFAULT_SIZE,
        overlay = DEFAULT_OVERLAY,
        nftables = DEFAULT_NFTABLES,
        perf = False,
        kvm_use_cpu_nums = False,
        in_sandbox_cgroup = "v1",
        timeout = DEFAULT_TIMEOUT,
        shard_count = DEFAULT_SHARD_COUNT,
        **_kwargs):
    _ = (
        use_tmpfs,
        add_fusefs,
        add_overlay,
        add_host_uds,
        add_host_connector,
        add_host_fifo,
        add_host_tty,
        add_hostinet,
        iouring,
        allow_native,
        leak_check,
        debug,
        container,
        tags,
        save,
        perf,
        kvm_use_cpu_nums,
        in_sandbox_cgroup,
    )
    if ":" not in test:
        fail("syscall_test test label must contain ':': " + test)
    target = test.split(":", 1)[1]
    if target not in DECLARATION_LINES:
        fail("syscall_test target '{}' missing from DECLARATION_LINES".format(target))
    timeout_explicit = timeout != None
    resolved_timeout = timeout if timeout_explicit else _SIZE_TIMEOUTS[size]
    variant = "_runsc_systrap"
    if overlay:
        variant += "_overlay"
    if add_directfs:
        variant += "_directfs"
    if nftables:
        variant += "_nftables"

    _syscall_test_policy(
        name = target + "__policy",
        target = target,
        policy_label = "//test/syscalls:" + target + variant,
        declaration = "test/syscalls/BUILD:{}".format(DECLARATION_LINES[target]),
        test_size = size,
        test_timeout = resolved_timeout,
        timeout_explicit = timeout_explicit,
        timeout_seconds = _BAZEL_TIMEOUTS[resolved_timeout],
        shard_count = shard_count,
        one_sandbox = one_sandbox,
        visibility = ["//visibility:public"],
    )

def _upstream_policy_json_impl(ctx):
    targets = {}
    for dep in ctx.attr.policies:
        info = dep[SyscallPolicyInfo]
        targets[info.target] = info.policy
    payload = {
        "release": RELEASE,
        "commit": COMMIT,
        "bazel_version": BAZEL_VERSION,
        "timeout_seconds": _BAZEL_TIMEOUTS,
        "timeout_reference": "https://bazel.build/reference/test-encyclopedia",
        "source_sha256": SOURCE_SHA256,
        "binary_targets": BINARY_TARGETS,
        "targets": targets,
    }
    out = ctx.actions.declare_file("policy.json")
    ctx.actions.write(
        output = out,
        content = json.encode_indent(payload, indent = "  ") + "\\n",
    )
    return [DefaultInfo(files = depset([out]))]

upstream_policy_json = rule(
    implementation = _upstream_policy_json_impl,
    attrs = {
        "policies": attr.label_list(
            mandatory = True,
            providers = [SyscallPolicyInfo],
        ),
    },
)
'''

_ROOT_BUILD_BAZEL = '''load("@rules_license//rules:license.bzl", "license")
load("@@//tests/upstream:upstream_bundle.bzl", "upstream_target_binary")
load("//:_upstream_meta.bzl", "AUX_TARGETS", "BINARY_TARGETS", "DECLARED_TARGETS")
load("//test/runner:defs.bzl", "upstream_policy_json")

package(default_visibility = ["//visibility:public"])

package_group(
    name = "sandbox",
    packages = ["public"],
)

license(
    name = "license",
    package_name = "gvisor",
)

upstream_policy_json(
    name = "policy_json",
    policies = ["//test/syscalls:" + t + "__policy" for t in DECLARED_TARGETS],
)

filegroup(
    name = "all_test_binaries",
    testonly = True,
    srcs = ["//test/syscalls/linux:" + t for t in BINARY_TARGETS],
)

filegroup(
    name = "all_aux_binaries",
    testonly = True,
    srcs = ["//test/syscalls/linux:" + t for t in AUX_TARGETS] + [
        "//test/cmd/test_app:test_app",
        "//test/syscalls/linux:exit_script",
        "//test/syscalls/linux/rseq:rseq",
    ],
)

[
    (
        upstream_target_binary(
            name = "arm64_" + t,
            testonly = True,
            out = t,
            platform = "@@//bazel/platforms:linux_arm64_gnu",
            src = "//test/syscalls/linux:" + t,
        ),
        upstream_target_binary(
            name = "x86_64_" + t,
            testonly = True,
            out = t,
            platform = "@@//bazel/platforms:linux_x86_64_gnu",
            src = "//test/syscalls/linux:" + t,
        ),
    )
    for t in BINARY_TARGETS
]
'''

def _validate_sha256(digest, url):
    token = digest.lower()
    if len(token) == 64 and all([c in "0123456789abcdef" for c in token.elems()]):
        return token
    fail("Invalid SHA-256 digest for {}: '{}'".format(url, digest))

def _gvisor_upstream_repo_impl(rctx):
    python = rctx.which("python3") or rctx.which("python")
    if not python:
        fail("python3 is required to prepare upstream gVisor test repository")

    rctx.download_and_extract(
        url = rctx.attr.url,
        sha256 = rctx.attr.sha256,
        strip_prefix = rctx.attr.strip_prefix,
    )

    prepare_script = rctx.path(rctx.attr._prepare_script)
    rctx.watch(prepare_script)
    res = rctx.execute([
        python,
        str(prepare_script),
        str(rctx.path(".")),
        rctx.attr.release,
        rctx.attr.commit,
        rctx.attr.bazel_version,
    ])
    if res.return_code != 0:
        fail("gvisor_upstream_prepare failed:\n{}\n{}".format(res.stdout, res.stderr))

    rctx.file("BUILD.bazel", _ROOT_BUILD_BAZEL, executable = False)
    rctx.file("tools/BUILD.bazel", _TOOLS_BUILD_BAZEL, executable = False)
    rctx.file("tools/compat_inc/sys/mount.h", _COMPAT_SYS_MOUNT_H, executable = False)
    rctx.file("tools/arch.bzl", _TOOLS_ARCH_BZL, executable = False)
    rctx.file("tools/defs.bzl", _TOOLS_DEFS_BZL.replace("@@REPO_NAME@@", rctx.name), executable = False)
    rctx.file("test/runner/BUILD.bazel", 'package(default_visibility = ["//visibility:public"])\n', executable = False)
    rctx.file("test/runner/defs.bzl", _TEST_RUNNER_DEFS_BZL, executable = False)

_gvisor_upstream_repo = repository_rule(
    implementation = _gvisor_upstream_repo_impl,
    attrs = {
        "url": attr.string(mandatory = True),
        "sha256": attr.string(mandatory = True),
        "strip_prefix": attr.string(mandatory = True),
        "release": attr.string(mandatory = True),
        "commit": attr.string(mandatory = True),
        "bazel_version": attr.string(mandatory = True),
        "_prepare_script": attr.label(default = Label("//bazel/overlays:gvisor_upstream_prepare.py")),
    },
)

def _gvisor_upstream_ext_impl(mctx):
    tags = []
    for mod in mctx.modules:
        if mod.is_root:
            tags.extend(mod.tags.tests)

    facts = {}
    for idx, tag in enumerate(tags):
        cached = mctx.facts.get(tag.url)
        if cached:
            facts[tag.url] = _validate_sha256(cached, tag.url)
        else:
            res = mctx.download(
                url = tag.url,
                output = "_probe_{}.tar.gz".format(idx),
            )
            facts[tag.url] = _validate_sha256(res.sha256, tag.url)

    for tag in tags:
        _gvisor_upstream_repo(
            name = tag.name,
            url = tag.url,
            sha256 = facts[tag.url],
            strip_prefix = tag.strip_prefix,
            release = tag.release,
            commit = tag.commit,
            bazel_version = tag.bazel_version,
        )

    return mctx.extension_metadata(reproducible = True, facts = facts)

gvisor_upstream = module_extension(
    implementation = _gvisor_upstream_ext_impl,
    tag_classes = {
        "tests": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "release": attr.string(mandatory = True),
            "commit": attr.string(mandatory = True),
            "bazel_version": attr.string(mandatory = True),
            "url": attr.string(mandatory = True),
            "strip_prefix": attr.string(mandatory = True),
        }),
    },
)
