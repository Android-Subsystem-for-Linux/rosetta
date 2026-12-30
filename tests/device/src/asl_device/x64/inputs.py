"""Assemble an xta64 rootfs with /boot, /dynamic, guest probes, and optional Box64 suite."""

from __future__ import annotations

import os
import shutil

from ..core.bazel import bazel_build_outputs, first_target_output, target_outputs
from ..core.context import DeviceContext
from ..core.stats import copy_file
from .box64 import (
    SIGNAL_YMM_PROGRAM,
    box64_suite_specs,
    collect_box64_files,
    index_box64_data,
    read_box64_manifest,
)


def run_x64_inputs(
    ctx: DeviceContext,
    *,
    output: str,
    official: bool,
    arch: str = "64",
    manifest: str,
) -> None:
    rootfs = os.path.join(ctx.path(output), "rootfs")
    shutil.rmtree(rootfs, ignore_errors=True)
    specs = box64_suite_specs(arch)
    targets = list(
        dict.fromkeys(
            [
                "//guest/xta64/linux:boot",
                "//guest/xta64/linux/tests/guest:all_probes",
                "@box64_src//:official_tests_data",
                *(target for pair in specs for target in pair),
            ]
        )
    )
    outputs, _ = bazel_build_outputs(ctx, "", *targets)
    boot_elf = first_target_output(outputs, "//guest/xta64/linux:boot")
    copy_file(boot_elf, os.path.join(rootfs, "boot"), 0o755)

    data_targets = list(
        dict.fromkeys(["@box64_src//:official_tests_data", *(data for _, data in specs)])
    )
    data_paths = [path for target in data_targets for path in target_outputs(outputs, target)]
    data_files = index_box64_data(data_paths)
    test01 = data_files.get("tests/test01")
    if not test01:
        raise RuntimeError("missing tests/test01 in @box64_src//:official_tests_data")
    copy_file(test01, os.path.join(rootfs, "dynamic"), 0o755)

    for probe in outputs.get("//guest/xta64/linux/tests/guest:all_probes", []):
        probe_name = os.path.basename(probe)
        copy_file(probe, os.path.join(rootfs, probe_name), 0o755)
        if probe_name == "signal-ymm":
            data_files[SIGNAL_YMM_PROGRAM] = probe

    if official or manifest:
        tests = (
            read_box64_manifest(ctx.path(manifest))
            if manifest
            else [
                test
                for manifest_target, _ in specs
                for test in read_box64_manifest(first_target_output(outputs, manifest_target))
            ]
        )
        staged = collect_box64_files(tests, data_files)
        if arch in ("64", "all") and SIGNAL_YMM_PROGRAM in data_files:
            staged[SIGNAL_YMM_PROGRAM] = data_files[SIGNAL_YMM_PROGRAM]
        for rel in sorted(staged):
            copy_file(staged[rel], os.path.join(rootfs, "box64", rel), 0o755)
    print(rootfs)
