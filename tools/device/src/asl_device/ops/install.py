"""APK installation and Baseline Profile generation commands."""

from __future__ import annotations

import os

from devtools_common.adb_sync import AdbClient

from ..core.bazel import bazel_build_outputs, first_target_output
from ..core.context import DeviceContext
from ..core.stats import copy_file
from .instrument import verify_junit_ok

_BASELINE_REMOTE_DIR = "/sdcard/Android/media/com.github.asl.rosetta.baselineprofile"


def run_install(ctx: DeviceContext, *, release: bool, with_test: bool) -> None:
    app_target = "//app:rosetta_release" if release else "//app:rosetta_debug"
    targets = [app_target]
    if with_test:
        targets.append("//app:rosetta_android_test")
    outputs, _ = bazel_build_outputs(ctx, "", *targets)
    adb = ctx.new_adb()
    for target in targets:
        apk = first_target_output(outputs, target)
        adb.install_apk(apk, allow_test=True)
        print(f"Installed {apk}")


def _pull_generated_profiles(adb: AdbClient, remote_dir: str, out_dir: str) -> int:
    os.makedirs(out_dir, exist_ok=True)
    listing = adb.shell("ls", "-1", remote_dir)
    pulled = 0
    has_baseline = False
    has_startup = False
    for raw in listing.splitlines():
        name = raw.strip()
        if name.endswith("-baseline-prof.txt"):
            adb.output("pull", f"{remote_dir}/{name}", os.path.join(out_dir, "baseline-prof.txt"))
            has_baseline = True
            pulled += 1
        elif name.endswith("-startup-prof.txt"):
            adb.output("pull", f"{remote_dir}/{name}", os.path.join(out_dir, "startup-prof.txt"))
            has_startup = True
            pulled += 1
    if has_startup and not has_baseline:
        copy_file(
            os.path.join(out_dir, "startup-prof.txt"),
            os.path.join(out_dir, "baseline-prof.txt"),
            0o644,
        )
        pulled += 1
    if pulled == 0:
        raise RuntimeError(f"no generated profile files found under {remote_dir}")
    return pulled


def run_baseline_profile(ctx: DeviceContext) -> None:
    app_target = "//app:rosetta_release"
    bench_target = "//app/benchmark:benchmark_apk"
    outputs, _ = bazel_build_outputs(ctx, "", app_target, bench_target)
    app_apk = first_target_output(outputs, app_target)
    bench_apk = first_target_output(outputs, bench_target)
    adb = ctx.new_adb()
    adb.install_apk(app_apk, allow_test=True)
    adb.install_apk(bench_apk, allow_test=True)
    adb.shell("rm", "-rf", _BASELINE_REMOTE_DIR)

    log_path = os.path.join(ctx.report, "baseline-profile.log")
    code = adb.run_logged(
        [
            "am",
            "instrument",
            "-w",
            "-e",
            "class",
            "com.github.asl.rosetta.baselineprofile.BaselineProfileGenerator",
            "-e",
            "targetAppId",
            "com.github.asl.rosetta",
            "com.github.asl.rosetta.baselineprofile/androidx.test.runner.AndroidJUnitRunner",
        ],
        log_path,
    )
    if code != 0:
        raise RuntimeError(f"BaselineProfileGenerator exited with status {code}, see {log_path}")
    verify_junit_ok(log_path)
    out_dir = os.path.join(ctx.root, "app", "profiles")
    pulled = _pull_generated_profiles(adb, _BASELINE_REMOTE_DIR, out_dir)
    print(f"Updated {pulled} profile file(s) under {out_dir}")
