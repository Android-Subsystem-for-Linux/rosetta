"""Declarative Bazel 9 cc_toolchain_config for local macOS hosts using xcrun-resolved clang."""

load("@rules_cc//cc:action_names.bzl", "ACTION_NAMES")
load(
    "@rules_cc//cc:cc_toolchain_config_lib.bzl",
    "artifact_name_pattern",
    "env_entry",
    "env_set",
    "feature",
    "flag_group",
    "flag_set",
    "tool_path",
    "variable_with_value",
)
load("@rules_cc//cc:defs.bzl", "CcToolchainConfigInfo")
load("@rules_cc//cc/common:cc_common.bzl", "cc_common")

_C_COMPILE_ACTIONS = [
    ACTION_NAMES.c_compile,
    ACTION_NAMES.assemble,
    ACTION_NAMES.preprocess_assemble,
]

_CPP_COMPILE_ACTIONS = [
    ACTION_NAMES.cpp_compile,
    ACTION_NAMES.linkstamp_compile,
    ACTION_NAMES.cpp_header_parsing,
    ACTION_NAMES.cpp_module_compile,
]

_ALL_COMPILE_ACTIONS = _C_COMPILE_ACTIONS + _CPP_COMPILE_ACTIONS

_ALL_LINK_ACTIONS = [
    ACTION_NAMES.cpp_link_executable,
    ACTION_NAMES.cpp_link_dynamic_library,
    ACTION_NAMES.cpp_link_nodeps_dynamic_library,
]

def _macos_cc_toolchain_config_impl(ctx):
    sdk_path = ctx.attr.sdk_path
    tool_paths = [
        tool_path(name = name, path = path)
        for name, path in sorted(ctx.attr.tool_paths.items())
    ]

    features = [
        feature(
            name = "default_compile_flags",
            enabled = True,
            flag_sets = [
                flag_set(
                    actions = _ALL_COMPILE_ACTIONS,
                    flag_groups = [
                        flag_group(
                            flags = [
                                "-isysroot",
                                sdk_path,
                                # Align with .bazelrc --macos_minimum_os=11.0 and rules_go cgo -macos 11.0.
                                "-mmacosx-version-min=11.0",
                                "-no-canonical-prefixes",
                            ],
                        ),
                    ],
                ),
                flag_set(
                    actions = _CPP_COMPILE_ACTIONS,
                    flag_groups = [flag_group(flags = ["-std=c++17"])],
                ),
            ],
        ),
        feature(
            name = "default_link_flags",
            enabled = True,
            flag_sets = [
                flag_set(
                    actions = _ALL_LINK_ACTIONS,
                    flag_groups = [
                        flag_group(
                            flags = [
                                "-isysroot",
                                sdk_path,
                                "-mmacosx-version-min=11.0",
                                "-no-canonical-prefixes",
                                "-headerpad_max_install_names",
                                "-lc++",
                                "-lm",
                            ],
                        ),
                    ],
                ),
            ],
        ),
        # macOS BSD ar does not accept GNU -D; use `rcs` with ZERO_AR_DATE=1 for reproducibility.
        feature(
            name = "archiver_flags",
            enabled = True,
            env_sets = [
                env_set(
                    actions = [ACTION_NAMES.cpp_link_static_library],
                    env_entries = [env_entry(key = "ZERO_AR_DATE", value = "1")],
                ),
            ],
            flag_sets = [
                flag_set(
                    actions = [ACTION_NAMES.cpp_link_static_library],
                    flag_groups = [
                        flag_group(
                            expand_if_available = "output_execpath",
                            flags = ["rcs", "%{output_execpath}"],
                        ),
                        flag_group(
                            expand_if_available = "libraries_to_link",
                            flag_groups = [
                                flag_group(
                                    expand_if_equal = variable_with_value(
                                        name = "libraries_to_link.type",
                                        value = "object_file",
                                    ),
                                    flags = ["%{libraries_to_link.name}"],
                                ),
                                flag_group(
                                    expand_if_equal = variable_with_value(
                                        name = "libraries_to_link.type",
                                        value = "object_file_group",
                                    ),
                                    flags = ["%{libraries_to_link.object_files}"],
                                    iterate_over = "libraries_to_link.object_files",
                                ),
                            ],
                            iterate_over = "libraries_to_link",
                        ),
                    ],
                ),
            ],
        ),
        feature(
            name = "set_soname",
            enabled = True,
            flag_sets = [
                flag_set(
                    actions = [
                        ACTION_NAMES.cpp_link_dynamic_library,
                        ACTION_NAMES.cpp_link_nodeps_dynamic_library,
                    ],
                    flag_groups = [
                        flag_group(
                            expand_if_available = "runtime_solib_name",
                            flags = ["-Wl,-install_name,@rpath/%{runtime_solib_name}"],
                        ),
                    ],
                ),
            ],
        ),
        feature(
            name = "runtime_library_search_directories",
            flag_sets = [
                flag_set(
                    actions = _ALL_LINK_ACTIONS,
                    flag_groups = [
                        flag_group(
                            expand_if_available = "runtime_library_search_directories",
                            flag_groups = [
                                flag_group(
                                    flags = [
                                        "-Xlinker",
                                        "-rpath",
                                        "-Xlinker",
                                        "@loader_path/%{runtime_library_search_directories}",
                                    ],
                                ),
                            ],
                            iterate_over = "runtime_library_search_directories",
                        ),
                    ],
                ),
            ],
        ),
        feature(name = "supports_pic", enabled = True),
        feature(name = "supports_dynamic_linker", enabled = True),
        feature(
            name = "dbg",
            flag_sets = [
                flag_set(
                    actions = _ALL_COMPILE_ACTIONS,
                    flag_groups = [flag_group(flags = ["-g"])],
                ),
            ],
        ),
        feature(
            name = "opt",
            flag_sets = [
                flag_set(
                    actions = _ALL_COMPILE_ACTIONS,
                    flag_groups = [flag_group(flags = ["-O2", "-DNDEBUG"])],
                ),
                flag_set(
                    actions = _ALL_LINK_ACTIONS,
                    flag_groups = [flag_group(flags = ["-Wl,-dead_strip"])],
                ),
            ],
        ),
        feature(name = "fastbuild"),
        feature(
            name = "user_compile_flags",
            enabled = True,
            flag_sets = [
                flag_set(
                    actions = _ALL_COMPILE_ACTIONS,
                    flag_groups = [
                        flag_group(
                            expand_if_available = "user_compile_flags",
                            flags = ["%{user_compile_flags}"],
                            iterate_over = "user_compile_flags",
                        ),
                    ],
                ),
            ],
        ),
    ]

    return cc_common.create_cc_toolchain_config_info(
        ctx = ctx,
        artifact_name_patterns = [
            artifact_name_pattern(
                category_name = "dynamic_library",
                prefix = "lib",
                extension = ".dylib",
            ),
        ],
        features = features,
        cxx_builtin_include_directories = list(ctx.attr.builtin_include_directories),
        toolchain_identifier = "macos-xcrun-clang",
        host_system_name = ctx.attr.target_system_name,
        target_system_name = ctx.attr.target_system_name,
        target_cpu = ctx.attr.target_cpu,
        target_libc = "macosx",
        compiler = "clang",
        abi_version = "local",
        abi_libc_version = "local",
        tool_paths = tool_paths,
    )

macos_cc_toolchain_config = rule(
    implementation = _macos_cc_toolchain_config_impl,
    attrs = {
        "builtin_include_directories": attr.string_list(mandatory = True),
        "sdk_path": attr.string(mandatory = True),
        "target_cpu": attr.string(mandatory = True),
        "target_system_name": attr.string(mandatory = True),
        "tool_paths": attr.string_dict(mandatory = True),
    },
    provides = [CcToolchainConfigInfo],
)
