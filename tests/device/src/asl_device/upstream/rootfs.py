"""Upstream rootfs staging and guest path derivation."""

from __future__ import annotations

import os
from collections.abc import Callable, Mapping, Sequence

from devtools_common.adb_core import APP_PACKAGE

from ..core.context import DeviceContext
from ..core.rootfs import TarArchiveBuilder, write_tar_file
from ..core.stats import file_digest, write_json
from ..core.workspace import DeviceWorkspace

_ROOTFS_DIRS: tuple[str, ...] = (
    "bin",
    "etc",
    "sbin",
    "usr",
    "usr/bin",
    "usr/lib",
    "lib",
    "lib/aarch64-linux-gnu",
    "lib/x86_64-linux-gnu",
    "lib64",
    "home",
    "root",
    "var",
    "out",
    "tmp",
    "proc",
    "sys",
    "dev",
    "_main",
    "_main/test",
    "_main/test/syscalls",
    "_main/test/syscalls/linux",
    "_main/test/syscalls/linux/rseq",
    "_main/test/cmd",
    "_main/test/cmd/test_app",
)

_BUSYBOX_APPLETS: tuple[str, ...] = (
    "true",
    "false",
    "sleep",
    "sh",
    "cat",
    "uname",
    "ls",
    "stat",
    "touch",
    "mkdir",
    "rm",
    "cp",
    "mv",
    "readlink",
    "id",
)


def upstream_rootfs_guest_path(arch: str, host_path: str) -> str:
    marker = f"upstream_rootfs_{arch}/"
    slash = host_path.replace("\\", "/")
    if marker not in slash:
        raise ValueError(f"cannot derive guest rootfs path from {host_path} (expected {marker})")
    _, rel = slash.split(marker, 1)
    if not rel or rel.startswith("/") or ".." in rel:
        raise ValueError(f"cannot derive guest rootfs path from {host_path} (expected {marker})")
    return rel


def upstream_aux_guest_path(name: str) -> str:
    if name == "test_app":
        return "_main/test/cmd/test_app/test_app"
    if name == "rseq":
        return "_main/test/syscalls/linux/rseq/rseq"
    return f"_main/test/syscalls/linux/{name}"


def _build_rootfs_archive(
    builder: TarArchiveBuilder,
    busybox: str,
    rootfs_files: Mapping[str, str],
    aux_files: Mapping[str, str],
    targets: Sequence[str],
    target_path: Callable[[str], str],
) -> None:
    builder.directories(*_ROOTFS_DIRS)
    builder.add_etc()
    # execveat(AT_SYMLINK_NOFOLLOW) tests need /bin/echo to be a regular file.
    for name in ("bin/busybox", "bin/echo"):
        builder.add_file(name, busybox)
    for applet in _BUSYBOX_APPLETS:
        if f"bin/{applet}" not in rootfs_files:
            builder.add_symlink(f"bin/{applet}", "busybox")
    builder.add_symlink("usr/bin/env", "../../bin/busybox")
    for guest_path in sorted(rootfs_files):
        builder.add_file(guest_path, rootfs_files[guest_path])
    for guest_path in sorted(aux_files):
        builder.add_file(guest_path, aux_files[guest_path])
    for target in targets:
        builder.add_file(f"bin/{target}", target_path(target))


def stage_upstream_rootfs(
    ctx: DeviceContext,
    ws: DeviceWorkspace,
    *,
    private_dir: str,
    rootfs_files: Mapping[str, str],
    aux_files: Mapping[str, str],
    targets: Sequence[str],
    target_path: Callable[[str], str],
) -> None:
    """Replace the app-private guest rootfs and verify SHA-256 of every staged test ELF."""
    try:
        uid, gid = ws.adb.owner("run-as", APP_PACKAGE)
    except Exception as exc:
        raise RuntimeError(f"the product APK must be installed: {exc}") from exc
    busybox = ctx.resolve_data("busybox")
    local_tar = os.path.join(ctx.report, "rootfs.tar")
    try:
        write_tar_file(
            local_tar,
            uid,
            gid,
            lambda b: _build_rootfs_archive(
                b, busybox, rootfs_files, aux_files, targets, target_path
            ),
        )
        ws.push(local_tar, "rootfs.tar")
    finally:
        if os.path.exists(local_tar):
            os.remove(local_tar)

    for step in (
        ("rm", "-rf", private_dir),
        ("mkdir", "-p", private_dir),
        ("tar", "xf", ws.path("rootfs.tar"), "-C", private_dir),
    ):
        ws.run_as(*step)
    # Small emulator disks do not hold a second copy of the suite for the whole run.
    ws.adb.output("shell", "rm", ws.path("rootfs.tar"))

    binaries = [f"{private_dir}/bin/{target}" for target in targets]
    out = ws.run_as("sha256sum", *binaries)
    staged: dict[str, str] = {}
    for line in out.strip().splitlines():
        fields = line.split()
        if len(fields) == 2:
            staged[os.path.basename(fields[1])] = fields[0]
    for target in targets:
        if staged.get(target) != file_digest(target_path(target)):
            raise RuntimeError(f"staged {target} differs from the original ELF")
    write_json(os.path.join(ctx.report, "staged-elf.json"), staged)
