"""APK installation and Baseline Profile generation commands."""

from __future__ import annotations

import os

from devtools_common.adb_sync import AdbClient

from ..core.bazel import bazel_build_outputs, first_target_output
from ..core.context import DeviceContext
from ..core.stats import copy_file
from .instrument import verify_junit_ok

_BASELINE_REMOTE_DIR = "/sdcard/Android/media/com.github.asl.rosetta.baselineprofile"
SPLIT_FEATURES: tuple[str, ...] = (
    "graphics",
    "graphics_turnip",
    "graphics_panvk",
    "graphics_radv",
    "audio",
    "codec",
    "camera",
    "bluetooth",
    "tpm",
    "inference",
    "inference_qnn",
    "inference_neuropilot",
    "devtools",
)


def parse_install_features(raw: str) -> list[str]:
    trimmed = raw.strip()
    if not trimmed or trimmed.lower() == "none":
        return []
    if trimmed.lower() == "all":
        return list(SPLIT_FEATURES)
    out: list[str] = []
    seen: set[str] = set()
    for item in trimmed.split(","):
        val = item.strip()
        if not val:
            raise ValueError(f"empty feature name in --features={raw!r}")
        if val not in SPLIT_FEATURES:
            raise ValueError(
                f"unknown feature split {val!r} (allowed: {', '.join(SPLIT_FEATURES)}, all, none)"
            )
        if val not in seen:
            seen.add(val)
            out.append(val)
    return out


def resolve_install_targets(
    *,
    release: bool,
    with_test: bool,
    splits: bool = False,
    features: str = "",
) -> tuple[list[str], str | None]:
    variant = "release" if release else "debug"
    test_target = "//app:rosetta_android_test" if with_test else None
    if not splits:
        if features.strip():
            raise ValueError("--features requires --splits")
        return [f"//app:rosetta_{variant}"], test_target
    feature_list = parse_install_features(features)
    app_targets = [
        f"//app:rosetta_{variant}_base",
        *(f"//app:rosetta_{variant}_split_{feat}" for feat in feature_list),
    ]
    return app_targets, test_target


def run_install(
    ctx: DeviceContext,
    *,
    release: bool,
    with_test: bool,
    splits: bool = False,
    features: str = "",
) -> None:
    app_targets, test_target = resolve_install_targets(
        release=release,
        with_test=with_test,
        splits=splits,
        features=features,
    )
    build_targets = [*app_targets, *([test_target] if test_target else [])]
    outputs, _ = bazel_build_outputs(ctx, "", *build_targets)
    adb = ctx.new_adb()
    if splits:
        apks = [first_target_output(outputs, target) for target in app_targets]
        adb.install_multiple(apks, allow_test=True)
        print(f"Installed split APKs: {', '.join(apks)}")
    else:
        apk = first_target_output(outputs, app_targets[0])
        adb.install_apk(apk, allow_test=True)
        print(f"Installed {apk}")
    if test_target:
        test_apk = first_target_output(outputs, test_target)
        adb.install_apk(test_apk, allow_test=True)
        print(f"Installed {test_apk}")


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
