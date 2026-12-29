"""Tests for Bazel BEP parsing, argument generation, version checks, and canonical repos."""

from __future__ import annotations

from pathlib import Path

import pytest

from asl_device.core.bazel import (
    bazel_build_args,
    first_target_output,
    parse_bep_outputs,
    verify_bazel_version_output,
)


def test_parse_bep_outputs(tmp_path: Path) -> None:
    local_apk = tmp_path / "execroot" / "app" / "rosetta_debug.apk"
    rbe_apk = (
        tmp_path
        / "bazel-out"
        / "android_arm64-fastbuild"
        / "bin"
        / "app"
        / "rosetta_android_test.apk"
    )
    ignored = tmp_path / "bazel-out" / "android_arm64-fastbuild" / "bin" / "app" / "validation.ok"
    for p in (local_apk, rbe_apk, ignored):
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text("ok", encoding="utf-8")

    local_slash = local_apk.as_posix()
    if not local_slash.startswith("/"):
        local_slash = "/" + local_slash
    bep_path = tmp_path / "bep.json"
    bep_path.write_text(
        "\n".join(
            [
                f'{{"id":{{"namedSet":{{"id":"1"}}}},"namedSetOfFiles":{{"files":[{{"name":"app/rosetta_debug.apk","uri":"file://{local_slash}"}}]}}}}',
                '{"id":{"namedSet":{"id":"2"}},"namedSetOfFiles":{"files":[{"name":"app/rosetta_android_test.apk","pathPrefix":["bazel-out","android_arm64-fastbuild","bin"],"uri":"bytestream://remote.buildbuddy.io/blobs/abc/2"}],"fileSets":[{"id":"1"}]}}',
                '{"id":{"namedSet":{"id":"3"}},"namedSetOfFiles":{"files":[{"name":"app/validation.ok","pathPrefix":["bazel-out","android_arm64-fastbuild","bin"]}]}}',
                '{"id":{"targetCompleted":{"label":"@@//app:rosetta_debug"}},"completed":{"success":true,"outputGroup":[{"name":"default","fileSets":[{"id":"1"}]},{"name":"_validation","fileSets":[{"id":"3"}]}]}}',
                '{"id":{"targetCompleted":{"label":"@@//app:rosetta_debug","aspect":"//bazel/ide:aspect.bzl%ide"}},"completed":{"success":true,"outputGroup":[{"name":"default","fileSets":[{"id":"3"}]}]}}',
                '{"id":{"targetCompleted":{"label":"//app:rosetta_android_test"}},"completed":{"success":true,"outputGroup":[{"name":"default","fileSets":[{"id":"2"}]}]}}',
            ]
        )
        + "\n",
        encoding="utf-8",
    )

    by_target, paths = parse_bep_outputs(str(tmp_path), str(bep_path))
    assert by_target["//app:rosetta_debug"] == [str(local_apk)]
    assert by_target["//app:rosetta_android_test"] == [str(rbe_apk), str(local_apk)]
    assert paths == [str(local_apk), str(rbe_apk)]


def test_bazel_build_args() -> None:
    got = bazel_build_args("rbe", "android_release", "/tmp/bep.json", "//app:rosetta_release")
    assert got == [
        "build",
        "--config=rbe",
        "--config=android_release",
        "--remote_download_outputs=toplevel",
        "--build_event_json_file=/tmp/bep.json",
        "//app:rosetta_release",
    ]


def test_verify_bazel_version_output() -> None:
    verify_bazel_version_output("/usr/bin/bazel", "bazel 9.3.3\n", "9.3.3")
    with pytest.raises(RuntimeError, match=r"want 9\.3\.3"):
        verify_bazel_version_output("/opt/homebrew/bin/bazel", "bazel 8.3.1\n", "9.3.3")


def test_target_outputs_canonical_external_repo() -> None:
    outputs = {
        "+remote_deps+box64_src//:official_tests_manifest": ["/out/manifest.json"],
        "//app:rosetta_debug": ["/out/app.apk"],
    }
    assert (
        first_target_output(outputs, "@box64_src//:official_tests_manifest") == "/out/manifest.json"
    )
    assert first_target_output(outputs, "//app:rosetta_debug") == "/out/app.apk"
