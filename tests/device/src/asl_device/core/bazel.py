"""Inner Bazel discovery, .bazelversion verification, builds, and BEP JSON output parsing."""

from __future__ import annotations

import contextlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import urllib.parse
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any

from devtools_common.platform import is_windows
from devtools_common.subprocess_util import run_process_logged

from .context import DeviceContext


def expected_bazel_version(root: str) -> str:
    ver_file = Path(root, ".bazelversion")
    if not ver_file.is_file():
        return ""
    return ver_file.read_text(encoding="utf-8").strip()


def verify_bazel_version_output(bin_path: str, output: str, want_version: str) -> None:
    for line in output.splitlines():
        fields = line.split()
        if len(fields) >= 2 and fields[0].lower() == "bazel":
            if fields[1] == want_version:
                return
            raise RuntimeError(
                f"bazel binary {bin_path} reports version {fields[1]}, want {want_version} "
                "(.bazelversion); set BAZEL_REAL/BAZEL or install bazelisk"
            )
    raise RuntimeError(
        f"bazel binary {bin_path} returned unexpected --version output {output.strip()!r}, "
        f"want {want_version} (.bazelversion)"
    )


def cached_bazel_bin(version: str) -> str:
    if not version:
        return ""
    if is_windows():
        os_name = "windows"
        exe = "bazel.exe"
    else:
        os_name = os.uname().sysname.lower()
        exe = "bazel"
    try:
        machine = os.uname().machine.lower()
    except AttributeError:
        machine = os.environ.get("PROCESSOR_ARCHITECTURE", "x86_64").lower()
    arch = {"amd64": "x86_64", "aarch64": "arm64"}.get(machine, machine)
    classifier = f"{os_name}-{arch}"

    gradle_home = os.environ.get("GRADLE_USER_HOME", "").strip()
    if not gradle_home:
        home = os.path.expanduser("~")
        if not home:
            return ""
        gradle_home = os.path.join(home, ".gradle")
    candidate = os.path.join(gradle_home, "bazel-toolchains", version, classifier, exe)
    return candidate if os.path.isfile(candidate) else ""


def resolve_bazel_bin(ctx: DeviceContext) -> str:
    if ctx.resolved_bazel:
        return ctx.resolved_bazel
    want_version = expected_bazel_version(ctx.root)
    candidate = (
        os.environ.get("BAZEL_REAL", "").strip()
        or os.environ.get("BAZEL", "").strip()
        or shutil.which("bazelisk")
        or cached_bazel_bin(want_version)
        or shutil.which("bazel")
        or ""
    )
    if not candidate:
        raise RuntimeError(
            f"no bazel binary found (need Bazel {want_version} per .bazelversion); "
            "set BAZEL_REAL/BAZEL or install bazelisk"
        )
    if want_version:
        res = subprocess.run(
            [candidate, "--version"],
            cwd=ctx.root,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            check=False,
        )
        out = res.stdout.decode("utf-8", errors="replace")
        if res.returncode != 0:
            raise RuntimeError(
                f"check bazel version via {candidate} --version: exit {res.returncode} ({out.strip()})"
            )
        verify_bazel_version_output(candidate, out, want_version)
    ctx.resolved_bazel = candidate
    return candidate


def bazel_build_args(
    base_config: str,
    target_config: str,
    bep_path: str,
    *targets: str,
) -> list[str]:
    args = ["build"]
    if base_config:
        args.append(f"--config={base_config}")
    if target_config and target_config != base_config:
        args.append(f"--config={target_config}")
    # Use --remote_download_outputs=toplevel (not the --remote_download_toplevel expansion flag)
    # after all --config flags so it overrides minimal download configs without Bazel's
    # dual-expansion warning.
    args.extend(
        [
            "--remote_download_outputs=toplevel",
            f"--build_event_json_file={bep_path}",
            *targets,
        ]
    )
    return args


def resolve_bep_file(root: str, file_obj: dict[str, Any]) -> str:
    uri = str(file_obj.get("uri", ""))
    if uri.startswith("file://"):
        parsed = urllib.parse.urlparse(uri)
        path_str = urllib.parse.unquote(parsed.path)
        if is_windows() and len(path_str) >= 3 and path_str[0] == "/" and path_str[2] == ":":
            path_str = path_str[1:]
        return os.path.normpath(path_str)
    name = str(file_obj.get("name", ""))
    if not name:
        return ""
    prefixes = [str(p) for p in file_obj.get("pathPrefix", [])]
    return os.path.join(root, *prefixes, *name.split("/"))


def parse_bep_outputs(root: str, bep_path: str) -> tuple[dict[str, list[str]], list[str]]:
    named_sets: dict[str, dict[str, Any]] = {}
    completed: list[tuple[str, list[str]]] = []

    with open(bep_path, encoding="utf-8") as fh:
        for raw_line in fh:
            line = raw_line.strip()
            if not line:
                continue
            ev: dict[str, Any] = json.loads(line)
            ev_id = ev.get("id", {})
            if not isinstance(ev_id, dict):
                continue
            named_set_id = ev_id.get("namedSet")
            named_set_files = ev.get("namedSetOfFiles")
            if isinstance(named_set_id, dict) and isinstance(named_set_files, dict):
                ns_id = str(named_set_id.get("id", ""))
                named_sets[ns_id] = named_set_files

            tc_id = ev_id.get("targetCompleted")
            tc_body = ev.get("completed")
            if (
                isinstance(tc_id, dict)
                and not tc_id.get("aspect")
                and isinstance(tc_body, dict)
                and tc_body.get("success")
            ):
                label = str(tc_id.get("label", "")).lstrip("@")
                set_ids: list[str] = []
                for og in tc_body.get("outputGroup", []):
                    if isinstance(og, dict) and og.get("name") == "default":
                        set_ids.extend(
                            str(fs["id"])
                            for fs in og.get("fileSets", [])
                            if isinstance(fs, dict) and fs.get("id")
                        )
                completed.append((label, set_ids))

    by_target: dict[str, list[str]] = {}
    seen_per_target: dict[str, set[str]] = {}
    seen_global: set[str] = set()
    flat_paths: list[str] = []

    def _walk_named_set(
        ns_id: str,
        visited: set[str],
        target_seen: set[str],
        target_list: list[str],
    ) -> None:
        if ns_id in visited:
            return
        visited.add(ns_id)
        ns = named_sets.get(ns_id)
        if ns is None:
            return
        for file_obj in ns.get("files", []):
            if not isinstance(file_obj, dict):
                continue
            full = resolve_bep_file(root, file_obj)
            if not full:
                continue
            if not os.path.exists(full):
                raise FileNotFoundError(f"bazel output missing: {full}")
            if full not in target_seen:
                target_seen.add(full)
                target_list.append(full)
            if full not in seen_global:
                seen_global.add(full)
                flat_paths.append(full)
        for child in ns.get("fileSets", []):
            if isinstance(child, dict) and child.get("id"):
                _walk_named_set(str(child["id"]), visited, target_seen, target_list)

    for label, set_ids in completed:
        visited: set[str] = set()
        target_seen = seen_per_target.setdefault(label, set())
        target_list = by_target.setdefault(label, [])
        for sid in set_ids:
            _walk_named_set(sid, visited, target_seen, target_list)

    return by_target, flat_paths


def target_outputs(outputs: Mapping[str, list[str]], target: str) -> list[str]:
    if outputs.get(target):
        return outputs[target]
    trimmed = target.lstrip("@")
    if outputs.get(trimmed):
        return outputs[trimmed]
    if "//" in trimmed:
        repo, rest = trimmed.split("//", 1)
        if repo:
            suffix = f"+{repo}//{rest}"
            for key, files in outputs.items():
                if (key == trimmed or key.endswith(suffix)) and files:
                    return files
    raise RuntimeError(f"bazel build produced no output for {target}")


def first_target_output(outputs: Mapping[str, list[str]], target: str) -> str:
    return target_outputs(outputs, target)[0]


def bazel_build_outputs(
    ctx: DeviceContext,
    config: str,
    *targets: str,
) -> tuple[dict[str, list[str]], list[str]]:
    bin_path = resolve_bazel_bin(ctx)
    fd, bep_path = tempfile.mkstemp(prefix="bazel-bep-", suffix=".json")
    os.close(fd)
    try:
        args = bazel_build_args(ctx.bazel_config, config, bep_path, *targets)
        res = subprocess.run(
            [bin_path, *args],
            cwd=ctx.root,
            stdin=subprocess.DEVNULL,
            stdout=sys.stderr,
            stderr=sys.stderr,
            check=False,
        )
        if res.returncode != 0:
            raise RuntimeError(f"{bin_path} {' '.join(args)}: exit status {res.returncode}")
        by_target, paths = parse_bep_outputs(ctx.root, bep_path)
        if not paths:
            raise RuntimeError(f"bazel build {' '.join(targets)} produced no output files")
        return by_target, paths
    finally:
        with contextlib.suppress(OSError):
            os.unlink(bep_path)


def bazel_build(ctx: DeviceContext, config: str, *targets: str) -> list[str]:
    _, paths = bazel_build_outputs(ctx, config, *targets)
    return paths


def bazel_build_single(ctx: DeviceContext, config: str, target: str) -> str:
    return bazel_build(ctx, config, target)[0]


def bazel_query(ctx: DeviceContext, expr: str) -> list[str]:
    bin_path = resolve_bazel_bin(ctx)
    res = subprocess.run(
        [bin_path, "query", expr],
        cwd=ctx.root,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=sys.stderr,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(f"bazel query {expr}: exit status {res.returncode}")
    return res.stdout.decode("utf-8", errors="replace").split()


def bazel_filter_compatible(
    ctx: DeviceContext,
    config: str,
    targets: Sequence[str],
) -> list[str]:
    if not targets:
        return []
    bin_path = resolve_bazel_bin(ctx)
    args = ["cquery"]
    if ctx.bazel_config:
        args.append(f"--config={ctx.bazel_config}")
    if config and config != ctx.bazel_config:
        args.append(f"--config={config}")
    args.extend(
        [
            f"set({' '.join(targets)})",
            "--output=starlark",
            '--starlark:expr="" if "IncompatiblePlatformProvider" in providers(target) else str(target.label)',
        ]
    )
    res = subprocess.run(
        [bin_path, *args],
        cwd=ctx.root,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=sys.stderr,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(f"bazel cquery compatible targets: exit status {res.returncode}")
    return [
        label
        for raw in res.stdout.decode("utf-8", errors="replace").splitlines()
        if (label := raw.strip().lstrip("@"))
    ]


def run_bazel_test_logged(
    ctx: DeviceContext,
    extra_args: Sequence[str],
    log_path: str | Path,
) -> None:
    bin_path = resolve_bazel_bin(ctx)
    args = ["test"]
    if ctx.bazel_config:
        args.append(f"--config={ctx.bazel_config}")
    args.extend(extra_args)
    rc = run_process_logged([bin_path, *args], log_path, cwd=ctx.root)
    if rc != 0:
        raise RuntimeError(f"{bin_path} {' '.join(args)}: exit status {rc}")
