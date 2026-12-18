"""Network benchmark runner (iperf3 & netperf staging, image import, and orchestration)."""

from __future__ import annotations

import hashlib
import os
import subprocess
import sys
import tempfile
import time
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from devtools_common.adb_core import APP_PACKAGE, resolve_adb_bin
from devtools_common.subprocess_util import shell_quote

from ..core.bazel import bazel_build_outputs
from ..core.context import DeviceContext
from ..core.docker import DockerClient
from ..core.rootfs import TarArchiveBuilder, resolve_glibc_and_busybox, write_tar_file
from ..core.stats import file_digest, write_json
from ..core.workspace import DeviceWorkspace
from .net_parse import (
    NetBenchPathResult,
    aggregate_path_rounds,
    format_netbench_summary,
    parse_netbench_paths,
    truncate_str,
)
from .net_suite import (
    NetBenchExecFn,
    collect_netbench_cpu_profiles,
    run_netbench_path,
)

NETBENCH_IMAGE_REPO = "rosetta-netbench"
NETBENCH_IMAGE_TAG = "latest"
NETBENCH_IMAGE_REF = f"{NETBENCH_IMAGE_REPO}:{NETBENCH_IMAGE_TAG}"
NETBENCH_DIGEST_LABEL = "dev.asl.netbench.digest"

_TARGET_NETBENCH_BINS = "//tests/bench/net:bins"
_TARGET_NETBENCH_LIBS = "//tests/bench/net:libs"


@dataclass
class NetBenchRunner:
    ctx: DeviceContext
    paths: list[str]
    duration: int
    crr_duration: int
    rounds: int
    cpu_profile: bool
    ws: DeviceWorkspace | None = None
    docker: DockerClient | None = None
    bins: dict[str, str] = field(default_factory=dict)
    libs: dict[str, str] = field(default_factory=dict)
    host_local_ip: str = ""
    app_uid: str = ""

    def _needs_docker(self) -> bool:
        return any(p != "native_lo" for p in self.paths)

    def _build_artifacts(self) -> None:
        outputs, _ = bazel_build_outputs(self.ctx, "", _TARGET_NETBENCH_BINS, _TARGET_NETBENCH_LIBS)
        self.bins = {os.path.basename(p): p for p in outputs.get(_TARGET_NETBENCH_BINS, [])}
        for req in ("iperf3", "netperf", "netserver"):
            if req not in self.bins:
                raise RuntimeError(f"{_TARGET_NETBENCH_BINS} missing expected binary {req}")
        self.libs = {os.path.basename(p): p for p in outputs.get(_TARGET_NETBENCH_LIBS, [])}

    def _push_native_runtime(self, glibc_dir: str) -> None:
        assert self.ws is not None
        for entry in sorted(Path(glibc_dir).iterdir(), key=lambda p: p.name):
            if entry.is_dir() or ".so" not in entry.name:
                continue
            self.ws.push(entry, f"lib/{entry.name}")
        for name in sorted(self.libs):
            self.ws.push(self.libs[name], f"lib/{name}")
        for name in sorted(self.bins):
            self.ws.push(self.bins[name], f"bin/{name}.bin")
            wrapper = (
                "#!/system/bin/sh\n"
                f"exec {self.ws.dir}/lib/ld-linux-aarch64.so.1 --library-path {self.ws.dir}/lib "
                f'{self.ws.dir}/bin/{name}.bin "$@"\n'
            )
            cmd = (
                f"cat <<'EOF' > {self.ws.dir}/bin/{name}\n"
                f"{wrapper}EOF\n"
                f"chmod 755 {self.ws.dir}/bin/{name}"
            )
            self.ws.adb.shell("sh", "-c", cmd)

    def _detect_host_network_info(self) -> None:
        assert self.ws is not None
        try:
            self.host_local_ip = self.ws.adb.shell(
                "sh",
                "-c",
                "ip -4 addr show scope global | awk '/inet /{print $2; exit}' | cut -d/ -f1",
            ).strip()
        except Exception:
            self.host_local_ip = ""
        try:
            self.app_uid = self.ws.adb.shell(
                "sh",
                "-c",
                f"dumpsys package {APP_PACKAGE} | "
                'awk -F= \'/(userId|appId)=/{gsub(/[^0-9]/, "", $2); '
                'if ($2 != "") { print $2; exit }}\'',
            ).strip()
        except Exception:
            self.app_uid = ""
        if (
            "sandbox_to_host" in self.paths or "bridge_to_host" in self.paths
        ) and not self.host_local_ip:
            raise RuntimeError(
                "no global IPv4 interface on device (required for sandbox_to_host/bridge_to_host)"
            )

    def _prepare_device(self) -> None:
        assert self.ws is not None
        self.ws.adb.ensure_screen_awake()
        self.ws.start_main_activity()
        self.ws.adb.shell("mkdir", "-p", self.ws.path("bin"), self.ws.path("lib"))
        libc_path, _ = resolve_glibc_and_busybox(self.ctx)
        self._push_native_runtime(os.path.dirname(libc_path))
        self._detect_host_network_info()
        meta = self.ctx.collect_device_meta(self.ws.adb, APP_PACKAGE, require_apk=False)
        identity = meta.gfx_identity()
        identity.update(
            {
                "paths": list(self.paths),
                "duration_s": self.duration,
                "crr_duration_s": self.crr_duration,
                "rounds": self.rounds,
                "host_local_ip": self.host_local_ip,
                "mask": self.ctx.mask,
            }
        )
        write_json(os.path.join(self.ctx.report, "identity.json"), identity)

    def _image_content_digest(self, libc_path: str, busybox_path: str) -> str:
        h = hashlib.sha256()
        for label, p in (
            ("libc", libc_path),
            ("busybox", busybox_path),
            *((f"bin/{k}", self.bins[k]) for k in sorted(self.bins)),
            *((f"lib/{k}", self.libs[k]) for k in sorted(self.libs)),
        ):
            h.update(f"{label}={file_digest(p)}\n".encode())
        return h.hexdigest()[:24]

    def _build_image_tar(self, b: TarArchiveBuilder) -> None:
        b.add_glibc_and_busybox(self.ctx, (), ("sh", "sleep", "kill", "cat", "rm"))
        for name in sorted(self.libs):
            b.add_file(f"lib/{name}", self.libs[name])
            b.add_symlink(f"lib/aarch64-linux-gnu/{name}", f"../{name}")
        for name in sorted(self.bins):
            b.add_file(f"bin/{name}", self.bins[name])

    def _import_image(self) -> None:
        assert self.docker is not None
        libc_path, busybox_path = resolve_glibc_and_busybox(self.ctx)
        digest = self._image_content_digest(libc_path, busybox_path)
        try:
            if self.docker.image_label(NETBENCH_IMAGE_REF, NETBENCH_DIGEST_LABEL) == digest:
                print(
                    f"netbench: reusing cached image {NETBENCH_IMAGE_REF} (digest={digest})",
                    file=sys.stderr,
                )
                return
        except Exception:
            pass
        fd, tmp_path = tempfile.mkstemp(prefix="rosetta-netbench-", suffix=".tar")
        os.close(fd)
        try:
            write_tar_file(tmp_path, 0, 0, self._build_image_tar)
            print(
                f"netbench: importing container image {NETBENCH_IMAGE_REF} (digest={digest})...",
                file=sys.stderr,
            )
            self.docker.import_image_file(
                NETBENCH_IMAGE_REPO,
                NETBENCH_IMAGE_TAG,
                tmp_path,
                labels={NETBENCH_DIGEST_LABEL: digest},
                timeout=300.0,
            )
        finally:
            if os.path.exists(tmp_path):
                os.remove(tmp_path)

    def start_host_servers(self, bind_ip: str, iperf_port: int, netperf_port: int) -> None:
        assert self.ws is not None
        self.stop_host_servers()
        pid_file = self.ws.path("srv.pids")
        script = (
            f"rm -f {pid_file}; "
            f"{self.ws.dir}/bin/iperf3 -s -B {bind_ip} -p {iperf_port} "
            f">/dev/null 2>&1 </dev/null & echo $! >> {pid_file}; "
            f"{self.ws.dir}/bin/netserver -L {bind_ip} -p {netperf_port} -D "
            f">/dev/null 2>&1 </dev/null & echo $! >> {pid_file}"
        )
        self.ws.adb.shell("sh", "-c", script)
        time.sleep(0.6)

    def stop_host_servers(self) -> None:
        if self.ws is None or not self.ws.dir:
            return
        pid_file = self.ws.path("srv.pids")
        script = (
            f"if [ -f {pid_file} ]; then for p in $(cat {pid_file}); do "
            f"kill $p 2>/dev/null || true; done; rm -f {pid_file}; fi"
        )
        try:
            self.ws.adb.shell("sh", "-c", script)
        except Exception:
            pass
        time.sleep(0.2)

    def native_exec(self) -> NetBenchExecFn:
        assert self.ws is not None
        ws = self.ws

        def _run(argv: Sequence[str], timeout_sec: float) -> tuple[str, str]:
            full = self.ctx.taskset([ws.path(f"bin/{argv[0]}"), *argv[1:]])
            res = subprocess.run(
                ws.adb.argv("shell", shell_quote(full)),
                stdin=subprocess.DEVNULL,
                capture_output=True,
                timeout=timeout_sec,
                check=False,
            )
            stdout = res.stdout.decode("utf-8", errors="replace")
            stderr = res.stderr.decode("utf-8", errors="replace")
            if res.returncode != 0:
                raise RuntimeError(f"exit {res.returncode}: {truncate_str(stderr, 200)}")
            return stdout, stderr

        return _run

    def container_exec(self, cid: str) -> NetBenchExecFn:
        assert self.docker is not None
        docker = self.docker
        return lambda argv, timeout_sec: docker.exec_container(cid, argv, timeout=timeout_sec)

    def start_sleep_container(
        self,
        network_mode: str,
        port_bindings: Mapping[str, Any] | None = None,
    ) -> str:
        assert self.docker is not None
        host_cfg: dict[str, Any] = {}
        if network_mode:
            host_cfg["NetworkMode"] = network_mode
        body: dict[str, Any] = {
            "Image": NETBENCH_IMAGE_REF,
            "Cmd": ["/bin/sleep", "600"],
            "Tty": False,
            "HostConfig": host_cfg,
        }
        if port_bindings:
            body["ExposedPorts"] = {spec: {} for spec in port_bindings}
            host_cfg["PortBindings"] = dict(port_bindings)
        cid = self.docker.create_container_with_config(body)
        try:
            self.docker.start_container(cid)
        except Exception:
            self.docker.remove_container(cid)
            raise
        return cid

    def execute(self) -> None:
        self._build_artifacts()
        with DeviceWorkspace.open(self.ctx) as ws:
            self.ws = ws
            try:
                self._prepare_device()
                docker_ctx = (
                    DockerClient.connect(self.ctx.serial, adb_bin=resolve_adb_bin(self.ctx.root))
                    if self._needs_docker()
                    else None
                )
                try:
                    if docker_ctx is not None:
                        self.docker = docker_ctx
                        self._import_image()
                    rounds_by_path: dict[str, list[NetBenchPathResult]] = {
                        p: [] for p in self.paths
                    }
                    for r_idx in range(self.rounds):
                        for p in self.paths:
                            rounds_by_path[p].append(run_netbench_path(self, p, r_idx))
                    medians = {p: aggregate_path_rounds(rounds_by_path[p]) for p in self.paths}
                    profiles = (
                        collect_netbench_cpu_profiles(self)
                        if self.cpu_profile and self.docker is not None
                        else {}
                    )
                finally:
                    if docker_ctx is not None:
                        docker_ctx.close()
            finally:
                self.stop_host_servers()

        report: dict[str, Any] = {
            "paths": list(self.paths),
            "rounds": {p: [r.to_json() for r in items] for p, items in rounds_by_path.items()},
            "median": {p: m.to_json() for p, m in medians.items()},
        }
        if profiles:
            report["cpu_profiles"] = {k: v.to_json() for k, v in profiles.items()}
        write_json(os.path.join(self.ctx.report, "results.json"), report)
        summary = format_netbench_summary(self.paths, medians, profiles)
        print(summary)
        Path(self.ctx.report, "summary.md").write_text(summary + "\n", encoding="utf-8")


def run_netbench(
    ctx: DeviceContext,
    *,
    paths_raw: str,
    duration: int,
    crr_duration: int,
    rounds: int,
    cpu_profile: bool,
) -> None:
    paths = parse_netbench_paths(paths_raw)
    if duration < 1 or crr_duration < 1 or rounds < 1:
        raise ValueError("--duration, --crr-duration, and --rounds must be >= 1")
    NetBenchRunner(
        ctx=ctx,
        paths=paths,
        duration=duration,
        crr_duration=crr_duration,
        rounds=rounds,
        cpu_profile=cpu_profile,
    ).execute()
