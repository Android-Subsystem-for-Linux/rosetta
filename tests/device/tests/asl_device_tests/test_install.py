"""Unit tests for single-APK and multi-split APK installation target resolution and adb calls."""

from __future__ import annotations

import ast
import os
from pathlib import Path
from unittest import mock

import pytest

from asl_device.core.context import DeviceContext
from asl_device.ops.install import (
    SPLIT_FEATURES,
    parse_install_features,
    resolve_install_targets,
    run_install,
)


def test_parse_install_features() -> None:
    assert parse_install_features("") == []
    assert parse_install_features("  none ") == []
    assert parse_install_features("all") == list(SPLIT_FEATURES)
    assert "graphics_turnip" in SPLIT_FEATURES
    assert "graphics_panvk" in SPLIT_FEATURES
    assert "graphics_radv" in SPLIT_FEATURES
    assert "inference" in SPLIT_FEATURES
    assert "inference_qnn" in SPLIT_FEATURES
    assert "inference_neuropilot" in SPLIT_FEATURES
    assert "usb" not in SPLIT_FEATURES
    assert parse_install_features("graphics, audio , graphics") == ["graphics", "audio"]
    assert resolve_install_targets(
        release=False,
        with_test=False,
        splits=True,
        features="inference,inference_qnn,inference_neuropilot,devtools",
    ) == (
        [
            "//app:rosetta_debug_base",
            "//app:rosetta_debug_split_inference",
            "//app:rosetta_debug_split_inference_qnn",
            "//app:rosetta_debug_split_inference_neuropilot",
            "//app:rosetta_debug_split_devtools",
        ],
        None,
    )
    with pytest.raises(ValueError, match="unknown feature split"):
        parse_install_features("graphics,unknown")
    with pytest.raises(ValueError, match="empty feature name"):
        parse_install_features("graphics,,audio")


def test_resolve_install_targets() -> None:
    assert resolve_install_targets(release=False, with_test=False) == (
        ["//app:rosetta_debug"],
        None,
    )
    assert resolve_install_targets(release=True, with_test=True) == (
        ["//app:rosetta_release"],
        "//app:rosetta_android_test",
    )
    assert resolve_install_targets(release=False, with_test=False, splits=True, features="") == (
        ["//app:rosetta_debug_base"],
        None,
    )
    assert resolve_install_targets(
        release=True,
        with_test=True,
        splits=True,
        features="graphics,audio",
    ) == (
        [
            "//app:rosetta_release_base",
            "//app:rosetta_release_split_graphics",
            "//app:rosetta_release_split_audio",
        ],
        "//app:rosetta_android_test",
    )
    with pytest.raises(ValueError, match="--features requires --splits"):
        resolve_install_targets(release=False, with_test=False, splits=False, features="graphics")


def test_run_install_splits_uses_install_multiple(tmp_path: Path) -> None:
    ctx = DeviceContext(root=str(tmp_path), name="install", report=str(tmp_path))
    fake_outputs = {
        "//app:rosetta_debug_base": ["/out/base.apk"],
        "//app:rosetta_debug_split_graphics": ["/out/split_graphics.apk"],
        "//app:rosetta_debug_split_audio": ["/out/split_audio.apk"],
        "//app:rosetta_android_test": ["/out/test.apk"],
    }
    fake_adb = mock.MagicMock()

    with (
        mock.patch(
            "asl_device.ops.install.bazel_build_outputs",
            return_value=(fake_outputs, []),
        ) as build_mock,
        mock.patch.object(DeviceContext, "new_adb", return_value=fake_adb),
    ):
        run_install(ctx, release=False, with_test=True, splits=True, features="graphics,audio")

    build_mock.assert_called_once_with(
        ctx,
        "",
        "//app:rosetta_debug_base",
        "//app:rosetta_debug_split_graphics",
        "//app:rosetta_debug_split_audio",
        "//app:rosetta_android_test",
    )
    fake_adb.install_multiple.assert_called_once_with(
        ["/out/base.apk", "/out/split_graphics.apk", "/out/split_audio.apk"],
        allow_test=True,
    )
    fake_adb.install_apk.assert_called_once_with("/out/test.apk", allow_test=True)


def _find_packaging_bzl() -> Path:
    for env_key in ("RUNFILES_DIR", "TEST_SRCDIR"):
        base = os.environ.get(env_key, "")
        if base:
            cand = Path(base) / "_main" / "app" / "packaging.bzl"
            if cand.is_file():
                return cand
    for parent in Path(__file__).resolve().parents:
        cand = parent / "app" / "packaging.bzl"
        if cand.is_file():
            return cand
    raise FileNotFoundError("unable to locate app/packaging.bzl")


def test_split_features_matches_app_packaging_bzl() -> None:
    packaging_path = _find_packaging_bzl()
    tree = ast.parse(packaging_path.read_text(encoding="utf-8"), filename=str(packaging_path))
    names: list[str] | None = None
    for node in tree.body:
        if (
            isinstance(node, ast.Assign)
            and len(node.targets) == 1
            and isinstance(node.targets[0], ast.Name)
            and node.targets[0].id == "FEATURE_SPLITS"
            and isinstance(node.value, ast.List)
        ):
            names = []
            for elt in node.value.elts:
                assert isinstance(elt, ast.Dict)
                entry = {
                    k.value: v.value
                    for k, v in zip(elt.keys, elt.values, strict=True)
                    if isinstance(k, ast.Constant)
                    and isinstance(k.value, str)
                    and isinstance(v, ast.Constant)
                    and isinstance(v.value, str)
                }
                names.append(entry["name"])
            break
    assert names is not None, f"FEATURE_SPLITS not found in {packaging_path}"
    assert len(names) == len(set(names)), f"duplicate names in FEATURE_SPLITS: {names}"
    assert set(SPLIT_FEATURES) == set(names), (
        f"SPLIT_FEATURES={sorted(SPLIT_FEATURES)} != FEATURE_SPLITS={sorted(names)}"
    )
