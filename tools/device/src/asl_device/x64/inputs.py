"""Assemble an xta64 rootfs with /boot, /dynamic, guest probes, and optional Box64 suite."""

from __future__ import annotations

import os
import shutil

from ..core.bazel import bazel_build_outputs, first_target_output, target_outputs
from ..core.context import DeviceContext
from ..core.stats import copy_file
from .box64 import collect_box64_files, index_box64_data, read_box64_manifest


def run_x64_inputs(
    ctx: DeviceContext,
    *,
    output: str,
    official: bool,
    manifest: str,
) -> None:
    rootfs = os.path.join(ctx.path(output), "rootfs")
    shutil.rmtree(rootfs, ignore_errors=True)
    outputs, _ = bazel_build_outputs(
        ctx,
        "",
        "//guest/xta64:boot",
        "//guest/xta64/tests/guest:all_probes",
        "@box64_src//:official_tests_manifest",
        "@box64_src//:official_tests_data",
    )
    boot_elf = first_target_output(outputs, "//guest/xta64:boot")
    copy_file(boot_elf, os.path.join(rootfs, "boot"), 0o755)

    data_paths = target_outputs(outputs, "@box64_src//:official_tests_data")
    data_files = index_box64_data(data_paths)
    test01 = data_files.get("tests/test01")
    if not test01:
        raise RuntimeError("missing tests/test01 in @box64_src//:official_tests_data")
    copy_file(test01, os.path.join(rootfs, "dynamic"), 0o755)

    for probe in outputs.get("//guest/xta64/tests/guest:all_probes", []):
        copy_file(probe, os.path.join(rootfs, os.path.basename(probe)), 0o755)

    if official or manifest:
        manifest_path = (
            ctx.path(manifest)
            if manifest
            else first_target_output(outputs, "@box64_src//:official_tests_manifest")
        )
        tests = read_box64_manifest(manifest_path)
        staged = collect_box64_files(tests, data_files)
        for rel in sorted(staged):
            copy_file(staged[rel], os.path.join(rootfs, "box64", rel), 0o755)
    print(rootfs)
