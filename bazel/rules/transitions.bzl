"""Reusable Starlark platform & flag transitions for cross-compilation targets."""

def _android_gfxstream_transition_impl(settings, attr):
    return {
        "//command_line_option:platforms": "//bazel/platforms:android_arm64_api26",
        "//command_line_option:compilation_mode": "opt",
        "//command_line_option:stamp": False,
        "@rules_rust//rust/settings:extra_rustc_flags": [],
        "//command_line_option:per_file_copt": [
            "(heap_memory|vk_common_operations)\\.cpp$@-D__ANDROID_UNAVAILABLE_SYMBOLS_ARE_WEAK__",
        ],
    }

_android_gfxstream_transition = transition(
    implementation = _android_gfxstream_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "//command_line_option:stamp",
        "@rules_rust//rust/settings:extra_rustc_flags",
        "//command_line_option:per_file_copt",
    ],
)

def _linux_guest_cxx_transition_impl(settings, attr):
    return {
        "//command_line_option:platforms": "//bazel/platforms:linux_arm64_guest",
        "//command_line_option:compilation_mode": "opt",
        "//command_line_option:stamp": False,
        "@rules_rust//rust/settings:extra_rustc_flags": [],
        "//command_line_option:linkopt": [
            "-lc++",
            "-lc++abi",
            "-lunwind",
            "-lm",
            "-Wl,--disable-new-dtags",
            "-Wl,-rpath,$ORIGIN:$ORIGIN/private:$ORIGIN/..:$ORIGIN/../private:$ORIGIN/../xta64:$ORIGIN/../../private:$ORIGIN/../../xta64",
        ],
    }

_linux_guest_cxx_transition = transition(
    implementation = _linux_guest_cxx_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "//command_line_option:stamp",
        "@rules_rust//rust/settings:extra_rustc_flags",
        "//command_line_option:linkopt",
    ],
)

def _linux_guest_opt_transition_impl(settings, attr):
    return {
        "//command_line_option:platforms": "//bazel/platforms:linux_arm64_guest",
        "//command_line_option:compilation_mode": "opt",
        "//command_line_option:stamp": False,
        "@rules_rust//rust/settings:extra_rustc_flags": list(attr.extra_rustc_flags),
    }

_linux_guest_opt_transition = transition(
    implementation = _linux_guest_opt_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "//command_line_option:stamp",
        "@rules_rust//rust/settings:extra_rustc_flags",
    ],
)

def _single_file_wrapper_impl(ctx):
    src = ctx.attr.src[0]
    files = src.files.to_list()
    if len(files) != 1:
        fail("transitioned_file {} expected 1 output from {}, got {}".format(ctx.label, src.label, len(files)))
    in_file = files[0]
    out_name = ctx.attr.out if ctx.attr.out else in_file.basename
    out = ctx.actions.declare_file(out_name)
    ctx.actions.symlink(
        output = out,
        target_file = in_file,
        is_executable = ctx.attr.executable,
    )
    providers = [DefaultInfo(files = depset([out]))]
    if OutputGroupInfo in src and hasattr(src[OutputGroupInfo], "_validation"):
        providers.append(OutputGroupInfo(_validation = src[OutputGroupInfo]._validation))
    return providers

android_gfxstream_so = rule(
    implementation = _single_file_wrapper_impl,
    attrs = {
        "src": attr.label(mandatory = True, cfg = _android_gfxstream_transition),
        "out": attr.string(default = ""),
        "executable": attr.bool(default = True),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
)

linux_guest_cxx_so = rule(
    implementation = _single_file_wrapper_impl,
    attrs = {
        "src": attr.label(mandatory = True, cfg = _linux_guest_cxx_transition),
        "out": attr.string(default = ""),
        "executable": attr.bool(default = True),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
)

linux_guest_opt_artifact = rule(
    implementation = _single_file_wrapper_impl,
    attrs = {
        "src": attr.label(mandatory = True, cfg = _linux_guest_opt_transition),
        "out": attr.string(default = ""),
        "executable": attr.bool(default = True),
        "extra_rustc_flags": attr.string_list(),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
)

def _android_arm64_build_transition_impl(settings, attr):
    is_release = attr.build_mode == "release"
    return {
        "//command_line_option:platforms": [Label("//bazel/platforms:android_arm64_api26")],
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

def _ensure_android_arm64_transition_impl(settings, attr):
    current = settings["//command_line_option:platforms"]
    if current and str(current[0]).endswith(":android_arm64_api26"):
        return {
            "//command_line_option:platforms": current,
            "//command_line_option:compilation_mode": settings["//command_line_option:compilation_mode"],
            "@rules_rust//rust/settings:extra_rustc_flags": settings["@rules_rust//rust/settings:extra_rustc_flags"],
        }
    return {
        "//command_line_option:platforms": [Label("//bazel/platforms:android_arm64_api26")],
        "//command_line_option:compilation_mode": "fastbuild",
        "@rules_rust//rust/settings:extra_rustc_flags": ["-Copt-level=2"],
    }

ensure_android_arm64_transition = transition(
    implementation = _ensure_android_arm64_transition_impl,
    inputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "@rules_rust//rust/settings:extra_rustc_flags",
    ],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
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
