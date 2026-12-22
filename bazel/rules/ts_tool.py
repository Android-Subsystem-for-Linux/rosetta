"""Hermetic TypeScript Protobuf codegen, esbuild bundling, and Node test runner."""

from __future__ import annotations

import argparse
import os
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path


def _resolve_path(raw: str, runfiles_dir: str | None) -> Path:
    p = Path(raw)
    if p.exists():
        return p.resolve()
    if runfiles_dir:
        rf = Path(runfiles_dir)
        if raw.startswith("../"):
            cand = rf / raw[3:]
        else:
            cand = rf / "_main" / raw
        if cand.exists():
            return cand.resolve()
    raise FileNotFoundError(f"input path not found: {raw!r} (runfiles={runfiles_dir!r})")


def _stage_pnpm_workspace(
    tmp_dir: Path,
    pnpm_bin: Path,
    node_bin: Path,
    store_tar: Path,
    workspace_tar: Path,
    pkg_rel: str,
) -> tuple[Path, Path, dict[str, str]]:
    work = tmp_dir / "work"
    store = tmp_dir / "store"
    home = tmp_dir / "home"
    work.mkdir(parents=True, exist_ok=True)
    store.mkdir(parents=True, exist_ok=True)
    home.mkdir(parents=True, exist_ok=True)

    with tarfile.open(store_tar, "r") as tf:
        tf.extractall(store, filter="data")
    with tarfile.open(workspace_tar, "r") as tf:
        tf.extractall(work, filter="data")

    env = dict(os.environ)
    env.pop("NODE_ENV", None)
    env["PATH"] = f"{node_bin.parent}{os.pathsep}{env.get('PATH') or os.defpath}"
    env["HOME"] = str(home)
    env["CI"] = "true"
    env["NODE_OPTIONS"] = "--max-old-space-size=4096"
    env["PNPM_MANAGE_PACKAGE_MANAGER_VERSIONS"] = "false"

    pkg_dir = work / pkg_rel
    if not (pkg_dir / "package.json").is_file():
        raise FileNotFoundError(
            f"pnpm workspace package not found at {pkg_rel!r}; add it to pnpm-workspace.yaml "
            "and pnpm.store(workspace_packages = [...])"
        )

    subprocess.run(
        [
            str(pnpm_bin),
            "install",
            "--offline",
            "--frozen-lockfile",
            "--trust-lockfile",
            "--filter",
            f"{{{pkg_rel}}}...",
            "--store-dir",
            str(store),
        ],
        cwd=work,
        env=env,
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )
    return work, pkg_dir, env


def _copy_staged_entries(
    manifest: Path,
    dest_root: Path,
    runfiles_dir: str | None,
) -> None:
    for line in manifest.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        src_raw, rel = line.strip().split("\t", 1)
        src = _resolve_path(src_raw, runfiles_dir)
        dst = dest_root / rel if rel != "." else dest_root
        if src.is_dir():
            shutil.copytree(src, dst, dirs_exist_ok=True)
        else:
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)


def _stage_ts_deps(
    manifest: Path | None,
    work_dir: Path,
    runfiles_dir: str | None,
) -> None:
    if manifest is None:
        return
    for line in manifest.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        dep_pkg_dir, src_raw, rel = line.strip().split("\t", 2)
        src = _resolve_path(src_raw, runfiles_dir)
        pkg_root = work_dir / dep_pkg_dir
        dst = pkg_root / rel if rel != "." else pkg_root
        if src.is_dir():
            shutil.copytree(src, dst, dirs_exist_ok=True)
        else:
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)


def _cmd_proto(args: argparse.Namespace) -> int:
    pnpm_bin = Path(args.pnpm).resolve()
    node_bin = Path(args.node).resolve()
    store_tar = Path(args.store).resolve()
    workspace_tar = Path(args.workspace).resolve()
    protoc_bin = Path(args.protoc).resolve()
    out_dir = Path(args.out_dir).resolve()
    includes = [Path(inc).resolve() for inc in args.include]
    protos = [Path(p).resolve() for p in args.protos]

    with tempfile.TemporaryDirectory(prefix="ts-proto-") as tmp:
        tmp_path = Path(tmp)
        _work, pkg_dir, env = _stage_pnpm_workspace(
            tmp_path, pnpm_bin, node_bin, store_tar, workspace_tar, args.pkg_dir
        )
        plugin_js = pkg_dir / "node_modules" / "@protobuf-ts" / "plugin" / "bin" / "protoc-gen-ts"
        if not plugin_js.is_file():
            raise FileNotFoundError(f"protoc-gen-ts not found at {plugin_js}")

        wrapper = tmp_path / "protoc-gen-ts-wrapper.sh"
        wrapper.write_text(f'#!/bin/sh\nexec "{node_bin}" "{plugin_js}" "$@"\n', encoding="utf-8")
        wrapper.chmod(wrapper.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

        if out_dir.exists():
            shutil.rmtree(out_dir)
        out_dir.mkdir(parents=True, exist_ok=True)

        cmd: list[str] = [str(protoc_bin)]
        for inc in includes:
            cmd.append(f"-I{inc}")
        cmd.append(f"--plugin=protoc-gen-ts={wrapper}")
        for opt in args.ts_opt:
            cmd.append(f"--ts_opt={opt}")
        cmd.append(f"--ts_out={out_dir}")
        cmd.extend(str(p) for p in protos)
        subprocess.run(cmd, env=env, check=True)
    return 0


def _cmd_bundle(args: argparse.Namespace) -> int:
    pnpm_bin = Path(args.pnpm).resolve()
    node_bin = Path(args.node).resolve()
    store_tar = Path(args.store).resolve()
    workspace_tar = Path(args.workspace).resolve()
    src_manifest = Path(args.src_manifest).resolve()
    dep_manifest = Path(args.dep_manifest).resolve() if args.dep_manifest else None
    out_file = Path(args.out).resolve()

    with tempfile.TemporaryDirectory(prefix="js-bundle-") as tmp:
        tmp_path = Path(tmp)
        work, pkg_dir, env = _stage_pnpm_workspace(
            tmp_path, pnpm_bin, node_bin, store_tar, workspace_tar, args.pkg_dir
        )
        _copy_staged_entries(src_manifest, pkg_dir, None)
        _stage_ts_deps(dep_manifest, work, None)

        esbuild_js = pkg_dir / "node_modules" / "esbuild" / "bin" / "esbuild"
        entry_path = pkg_dir / args.entry
        if not entry_path.is_file():
            raise FileNotFoundError(f"bundle entry not found: {entry_path}")

        out_file.parent.mkdir(parents=True, exist_ok=True)
        cmd: list[str] = [
            str(node_bin),
            str(esbuild_js),
            str(entry_path),
            "--bundle",
            f"--format={args.format}",
            f"--target={args.target}",
            f"--outfile={out_file}",
            "--legal-comments=none",
        ]
        if args.minify:
            cmd.append("--minify")
        if args.global_name:
            cmd.append(f"--global-name={args.global_name}")
        subprocess.run(cmd, cwd=pkg_dir, env=env, check=True)
    return 0


def _cmd_test(args: argparse.Namespace) -> int:
    runfiles_dir = os.environ.get("TEST_SRCDIR") or os.environ.get("RUNFILES_DIR")
    pnpm_bin = _resolve_path(args.pnpm, runfiles_dir)
    node_bin = _resolve_path(args.node, runfiles_dir)
    store_tar = _resolve_path(args.store, runfiles_dir)
    workspace_tar = _resolve_path(args.workspace, runfiles_dir)
    src_manifest = _resolve_path(args.src_manifest, runfiles_dir)
    dep_manifest = _resolve_path(args.dep_manifest, runfiles_dir) if args.dep_manifest else None

    with tempfile.TemporaryDirectory(prefix="ts-test-") as tmp:
        tmp_path = Path(tmp)
        work, pkg_dir, env = _stage_pnpm_workspace(
            tmp_path, pnpm_bin, node_bin, store_tar, workspace_tar, args.pkg_dir
        )
        _copy_staged_entries(src_manifest, pkg_dir, runfiles_dir)
        _stage_ts_deps(dep_manifest, work, runfiles_dir)

        if args.tsconfig:
            tsc_js = pkg_dir / "node_modules" / "typescript" / "bin" / "tsc"
            subprocess.run(
                [str(node_bin), str(tsc_js), "-p", str(pkg_dir / args.tsconfig), "--noEmit"],
                cwd=pkg_dir,
                env=env,
                check=True,
            )

        if args.test_entry:
            esbuild_js = pkg_dir / "node_modules" / "esbuild" / "bin" / "esbuild"
            built_tests: list[str] = []
            for idx, entry in enumerate(args.test_entry):
                out_mjs = tmp_path / f"test_{idx}.mjs"
                subprocess.run(
                    [
                        str(node_bin),
                        str(esbuild_js),
                        str(pkg_dir / entry),
                        "--bundle",
                        "--platform=node",
                        "--format=esm",
                        "--target=node22",
                        f"--outfile={out_mjs}",
                    ],
                    cwd=pkg_dir,
                    env=env,
                    check=True,
                )
                built_tests.append(str(out_mjs))
            subprocess.run(
                [str(node_bin), "--test", *built_tests],
                cwd=pkg_dir,
                env=env,
                check=True,
            )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_proto = sub.add_parser("proto")
    p_proto.add_argument("--pnpm", required=True)
    p_proto.add_argument("--node", required=True)
    p_proto.add_argument("--store", required=True)
    p_proto.add_argument("--workspace", required=True)
    p_proto.add_argument("--pkg-dir", required=True)
    p_proto.add_argument("--protoc", required=True)
    p_proto.add_argument("--out-dir", required=True)
    p_proto.add_argument("--include", action="append", default=[])
    p_proto.add_argument("--ts-opt", action="append", default=[])
    p_proto.add_argument("protos", nargs="+")

    p_bundle = sub.add_parser("bundle")
    p_bundle.add_argument("--pnpm", required=True)
    p_bundle.add_argument("--node", required=True)
    p_bundle.add_argument("--store", required=True)
    p_bundle.add_argument("--workspace", required=True)
    p_bundle.add_argument("--pkg-dir", required=True)
    p_bundle.add_argument("--src-manifest", required=True)
    p_bundle.add_argument("--dep-manifest", default="")
    p_bundle.add_argument("--entry", required=True)
    p_bundle.add_argument("--out", required=True)
    p_bundle.add_argument("--format", default="iife")
    p_bundle.add_argument("--target", default="chrome74")
    p_bundle.add_argument("--global-name", default="")
    p_bundle.add_argument("--minify", action="store_true")

    p_test = sub.add_parser("test")
    p_test.add_argument("--pnpm", required=True)
    p_test.add_argument("--node", required=True)
    p_test.add_argument("--store", required=True)
    p_test.add_argument("--workspace", required=True)
    p_test.add_argument("--pkg-dir", required=True)
    p_test.add_argument("--src-manifest", required=True)
    p_test.add_argument("--dep-manifest", default="")
    p_test.add_argument("--tsconfig", default="")
    p_test.add_argument("--test-entry", action="append", default=[])

    args = parser.parse_args()
    if args.command == "proto":
        return _cmd_proto(args)
    if args.command == "bundle":
        return _cmd_bundle(args)
    if args.command == "test":
        return _cmd_test(args)
    raise AssertionError(f"unexpected command: {args.command}")


if __name__ == "__main__":
    sys.exit(main())
