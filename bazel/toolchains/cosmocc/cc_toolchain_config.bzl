"""Bazel cc_toolchain_config for Cosmopolitan Libc (cosmocc) x86_64 and aarch64."""

load("@rules_cc//cc:action_names.bzl", "ACTION_NAMES")
load(
    "@rules_cc//cc:cc_toolchain_config_lib.bzl",
    "env_entry",
    "env_set",
    "feature",
    "flag_group",
    "flag_set",
    "tool_path",
)
load("@rules_cc//cc:defs.bzl", "CcToolchainConfigInfo")
load("@rules_cc//cc/common:cc_common.bzl", "cc_common")

ALL_COMPILE_ACTIONS = [
    ACTION_NAMES.c_compile,
    ACTION_NAMES.cpp_compile,
    ACTION_NAMES.assemble,
    ACTION_NAMES.preprocess_assemble,
]

ALL_LINK_ACTIONS = [
    ACTION_NAMES.cpp_link_executable,
    ACTION_NAMES.cpp_link_dynamic_library,
    ACTION_NAMES.cpp_link_nodeps_dynamic_library,
]

def _cosmocc_toolchain_config_impl(ctx):
    arch = ctx.attr.arch
    tool_paths = [
        tool_path(name = "gcc", path = "wrappers/{}-cc".format(arch)),
        tool_path(name = "cpp", path = "wrappers/{}-c++".format(arch)),
        tool_path(name = "ld", path = "wrappers/{}-ld".format(arch)),
        tool_path(name = "ar", path = "wrappers/{}-ar".format(arch)),
        tool_path(name = "nm", path = "wrappers/{}-nm".format(arch)),
        tool_path(name = "objcopy", path = "wrappers/{}-objcopy".format(arch)),
        tool_path(name = "objdump", path = "wrappers/{}-objdump".format(arch)),
        tool_path(name = "strip", path = "wrappers/{}-strip".format(arch)),
    ]

    default_compile_flags = feature(
        name = "default_compile_flags",
        enabled = True,
        flag_sets = [
            flag_set(
                actions = ALL_COMPILE_ACTIONS,
                flag_groups = [
                    flag_group(
                        flags = [
                            "-Os",
                            "-ffunction-sections",
                            "-fdata-sections",
                            "-fno-record-gcc-switches",
                            "-fno-pic",
                            "-fno-pie",
                        ],
                    ),
                ],
            ),
            flag_set(
                actions = [ACTION_NAMES.cpp_compile],
                flag_groups = [
                    flag_group(flags = ["-std=c++20"]),
                ],
            ),
        ],
    )

    default_link_flags = feature(
        name = "default_link_flags",
        enabled = True,
        flag_sets = [
            flag_set(
                actions = ALL_LINK_ACTIONS,
                flag_groups = [
                    flag_group(
                        flags = [
                            "-Wl,--gc-sections",
                            "-Wl,--build-id=none",
                        ],
                    ),
                ],
            ),
        ],
    )

    deterministic_env = feature(
        name = "deterministic_env",
        enabled = True,
        env_sets = [
            env_set(
                actions = ALL_COMPILE_ACTIONS + ALL_LINK_ACTIONS + [ACTION_NAMES.cpp_link_static_library],
                env_entries = [
                    env_entry(key = "SOURCE_DATE_EPOCH", value = "0"),
                ],
            ),
        ],
    )

    # Cosmocc does not use PIC; disable Bazel's automatic PIC feature.
    supports_pic = feature(
        name = "supports_pic",
        enabled = False,
    )

    dbg_feature = feature(
        name = "dbg",
        flag_sets = [
            flag_set(
                actions = ALL_COMPILE_ACTIONS,
                flag_groups = [flag_group(flags = ["-g"])],
            ),
        ],
    )

    opt_feature = feature(
        name = "opt",
        flag_sets = [
            flag_set(
                actions = ALL_COMPILE_ACTIONS,
                flag_groups = [flag_group(flags = ["-O2", "-DNDEBUG"])],
            ),
        ],
    )

    user_compile_flags = feature(
        name = "user_compile_flags",
        enabled = True,
        flag_sets = [
            flag_set(
                actions = ALL_COMPILE_ACTIONS,
                flag_groups = [
                    flag_group(
                        flags = ["%{user_compile_flags}"],
                        iterate_over = "user_compile_flags",
                        expand_if_available = "user_compile_flags",
                    ),
                ],
            ),
        ],
    )

    features = [
        default_compile_flags,
        default_link_flags,
        deterministic_env,
        supports_pic,
        dbg_feature,
        opt_feature,
        feature(name = "fastbuild"),
        user_compile_flags,
    ]

    repo_root = ctx.label.workspace_root
    builtin_dirs = [
        repo_root + "/include",
        repo_root + "/lib/gcc",
        repo_root + "/libexec/gcc",
        "/cosmocc",
    ]
    return cc_common.create_cc_toolchain_config_info(
        ctx = ctx,
        features = features,
        cxx_builtin_include_directories = builtin_dirs,
        toolchain_identifier = "cosmocc-{}".format(arch),
        host_system_name = "local",
        target_system_name = "{}-unknown-cosmo".format(arch),
        target_cpu = arch,
        target_libc = "cosmo",
        compiler = "cosmocc",
        abi_version = "cosmo",
        abi_libc_version = "cosmo",
        tool_paths = tool_paths,
    )

cosmocc_toolchain_config = rule(
    implementation = _cosmocc_toolchain_config_impl,
    attrs = {
        "arch": attr.string(mandatory = True, values = ["x86_64", "aarch64"]),
    },
    provides = [CcToolchainConfigInfo],
)
