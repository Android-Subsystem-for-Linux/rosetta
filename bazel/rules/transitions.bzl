"""Reusable Starlark platform & flag transitions for cross-compilation targets."""

_OPT_TRANSITION_OUTPUTS = [
    "//command_line_option:platforms",
    "//command_line_option:compilation_mode",
    "//command_line_option:stamp",
    "@rules_rust//rust/settings:extra_rustc_flags",
]

_LINUX_GUEST_CXX_LINKOPT = [
    "-lc++",
    "-lc++abi",
    "-lunwind",
    "-lm",
    "-Wl,--disable-new-dtags",
    "-Wl,-rpath,$ORIGIN:$ORIGIN/private:$ORIGIN/..:$ORIGIN/../private:$ORIGIN/../xta64:$ORIGIN/../../private:$ORIGIN/../../xta64",
]

def _make_opt_transition(platform, linkopt = None, use_attr_rustc_flags = False, use_attr_linkopts = False):
    def _impl(_settings, attr):
        res = {
            "//command_line_option:platforms": platform,
            "//command_line_option:compilation_mode": "opt",
            "//command_line_option:stamp": False,
            "@rules_rust//rust/settings:extra_rustc_flags": list(attr.extra_rustc_flags) if use_attr_rustc_flags else [],
        }
        if linkopt != None or use_attr_linkopts:
            res["//command_line_option:linkopt"] = list(linkopt or []) + (list(attr.extra_linkopts) if use_attr_linkopts else [])
        return res

    outputs = list(_OPT_TRANSITION_OUTPUTS)
    if linkopt != None or use_attr_linkopts:
        outputs.append("//command_line_option:linkopt")
    return transition(implementation = _impl, inputs = [], outputs = outputs)

def strip_external_repo_prefix(src):
    """Returns `src.short_path` with any leading `../<repo>/` external-repo prefix removed."""
    rel = src.short_path
    if rel.startswith("../"):
        parts = rel.split("/", 2)
        return parts[2] if len(parts) == 3 else src.basename
    return rel

def _single_file_wrapper_impl(ctx, *, rule_executable, default_out_to_name):
    src = ctx.attr.src[0]
    files = src.files.to_list()
    if len(files) != 1:
        fail("transitioned_file {} expected 1 output from {}, got {}".format(ctx.label, src.label, len(files)))
    in_file = files[0]
    if ctx.attr.out:
        out_name = ctx.attr.out
    elif default_out_to_name:
        out_name = ctx.label.name
    else:
        out_name = in_file.basename
    out = ctx.actions.declare_file(out_name)
    is_exec = True if rule_executable else ctx.attr.executable
    ctx.actions.symlink(
        output = out,
        target_file = in_file,
        is_executable = is_exec,
    )
    if rule_executable:
        default_info = DefaultInfo(files = depset([out]), executable = out)
    else:
        default_info = DefaultInfo(files = depset([out]))
    providers = [default_info]
    if OutputGroupInfo in src and hasattr(src[OutputGroupInfo], "_validation"):
        providers.append(OutputGroupInfo(_validation = src[OutputGroupInfo]._validation))
    return providers

def _single_file_artifact_impl(ctx):
    return _single_file_wrapper_impl(ctx, rule_executable = False, default_out_to_name = False)

def _single_file_executable_impl(ctx):
    return _single_file_wrapper_impl(ctx, rule_executable = True, default_out_to_name = True)

def make_single_file_rule(cfg, extra_attrs = {}, executable = False):
    """Creates a single-file wrapper rule applying `cfg` transition and forwarding `_validation`."""
    attrs = {
        "src": attr.label(mandatory = True, cfg = cfg),
        "out": attr.string(default = ""),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    }
    if not executable:
        attrs["executable"] = attr.bool(default = True)
    attrs.update(extra_attrs)
    return rule(
        implementation = _single_file_executable_impl if executable else _single_file_artifact_impl,
        attrs = attrs,
        executable = executable,
    )

android_gfxstream_so = make_single_file_rule(
    _make_opt_transition("//bazel/platforms:android_arm64_api29"),
)

linux_guest_cxx_so = make_single_file_rule(
    _make_opt_transition(
        "//bazel/platforms:linux_arm64_gnu",
        linkopt = _LINUX_GUEST_CXX_LINKOPT,
        use_attr_linkopts = True,
    ),
    extra_attrs = {"extra_linkopts": attr.string_list()},
)

linux_guest_opt_artifact = make_single_file_rule(
    _make_opt_transition("//bazel/platforms:linux_arm64_gnu", use_attr_rustc_flags = True),
    extra_attrs = {"extra_rustc_flags": attr.string_list()},
)

windows_arm64_pe_artifact = make_single_file_rule(
    _make_opt_transition("//bazel/platforms:windows_arm64"),
    extra_attrs = {"executable": attr.bool(default = False)},
)

windows_arm64ec_pe_artifact = make_single_file_rule(
    _make_opt_transition("//bazel/platforms:windows_arm64ec"),
    extra_attrs = {"executable": attr.bool(default = False)},
)

def _android_arm64_build_transition_impl(_settings, attr):
    is_release = attr.build_mode == "release"
    return {
        "//command_line_option:platforms": [Label("//bazel/platforms:android_arm64_api29")],
        "//command_line_option:compilation_mode": "opt" if is_release else "fastbuild",
        "//command_line_option:stamp": is_release,
        "@rules_rust//rust/settings:extra_rustc_flags": [] if is_release else ["-Copt-level=2"],
    }

android_arm64_build_transition = transition(
    implementation = _android_arm64_build_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "//command_line_option:stamp",
        "@rules_rust//rust/settings:extra_rustc_flags",
    ],
)

def _ensure_android_arm64_transition_impl(settings, _attr):
    current = settings["//command_line_option:platforms"]
    if current and str(current[0]).endswith(":android_arm64_api29"):
        return {
            "//command_line_option:platforms": current,
            "//command_line_option:compilation_mode": settings["//command_line_option:compilation_mode"],
            "//command_line_option:stamp": settings["//command_line_option:stamp"],
            "@rules_rust//rust/settings:extra_rustc_flags": settings["@rules_rust//rust/settings:extra_rustc_flags"],
        }
    return {
        "//command_line_option:platforms": [Label("//bazel/platforms:android_arm64_api29")],
        "//command_line_option:compilation_mode": "fastbuild",
        "//command_line_option:stamp": False,
        "@rules_rust//rust/settings:extra_rustc_flags": ["-Copt-level=2"],
    }

ensure_android_arm64_transition = transition(
    implementation = _ensure_android_arm64_transition_impl,
    inputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "//command_line_option:stamp",
        "@rules_rust//rust/settings:extra_rustc_flags",
    ],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "//command_line_option:stamp",
        "@rules_rust//rust/settings:extra_rustc_flags",
    ],
)

def _passthrough_artifact_impl(ctx):
    src = ctx.attr.src[0]
    providers = [DefaultInfo(files = src.files)]
    if OutputGroupInfo in src and hasattr(src[OutputGroupInfo], "_validation"):
        providers.append(OutputGroupInfo(_validation = src[OutputGroupInfo]._validation))
    return providers

android_arm64_artifact = rule(
    implementation = _passthrough_artifact_impl,
    attrs = {
        "src": attr.label(mandatory = True, cfg = ensure_android_arm64_transition),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
)
