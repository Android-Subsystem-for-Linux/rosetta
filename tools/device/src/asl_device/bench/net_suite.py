"""Network benchmark per-path suite execution and per-process CPU profiling."""

from __future__ import annotations

import sys
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Protocol

from devtools_common.adb_core import APP_PACKAGE

from ..core.context import DeviceContext
from ..core.docker import DockerClient
from ..core.workspace import DeviceWorkspace
from .net_parse import (
    NetBenchCPUProfile,
    NetBenchIperfTCP,
    NetBenchIperfUDP,
    NetBenchNetperfCRR,
    NetBenchNetperfRR,
    NetBenchPathResult,
    ProcTick,
    diff_proc_cpu,
    parse_iperf_tcp,
    parse_iperf_udp,
    parse_netperf_crr,
    parse_netperf_rr,
    parse_proc_ticks,
)

NetBenchExecFn = Callable[[Sequence[str], float], tuple[str, str]]
_RR_COLS = "throughput,mean_latency,p50_latency,p90_latency,p99_latency"
_CRR_COLS = "throughput,mean_latency,p99_latency"


class NetBenchHost(Protocol):
    ctx: DeviceContext
    ws: DeviceWorkspace | None
    docker: DockerClient | None
    paths: list[str]
    duration: int
    crr_duration: int
    host_local_ip: str
    app_uid: str

    def start_host_servers(self, bind_ip: str, iperf_port: int, netperf_port: int) -> None: ...
    def stop_host_servers(self) -> None: ...
    def native_exec(self) -> NetBenchExecFn: ...
    def container_exec(self, cid: str) -> NetBenchExecFn: ...
    def start_sleep_container(
        self,
        network_mode: str,
        port_bindings: Mapping[str, Any] | None = None,
        annotations: Mapping[str, str] | None = None,
    ) -> str: ...


def _start_container_servers(
    docker: DockerClient, cid: str, bind_ip: str, iperf_port: int, netperf_port: int
) -> None:
    iperf_cmd = ["/bin/iperf3", "-s", "-p", str(iperf_port)]
    netperf_cmd = ["/bin/netserver", "-p", str(netperf_port), "-D"]
    if bind_ip:
        iperf_cmd.extend(["-B", bind_ip])
        netperf_cmd.extend(["-L", bind_ip])
    docker.exec_container_detached(cid, iperf_cmd)
    docker.exec_container_detached(cid, netperf_cmd)
    time.sleep(1.2)


@dataclass(frozen=True)
class _SuiteRunner:
    host: NetBenchHost
    path_name: str
    round_idx: int
    exec_fn: NetBenchExecFn

    def _run_logged(self, key: str, argv: Sequence[str]) -> str:
        timeout = float(max(self.host.duration * 6, 45))
        stdout, stderr, err = "", "", None
        try:
            stdout, stderr = self.exec_fn(argv, timeout)
        except Exception as exc:
            err = exc
        content = f"$ {' '.join(argv)}\n--- stdout ---\n{stdout}"
        if stderr.strip():
            content += f"\n--- stderr ---\n{stderr}"
        Path(self.host.ctx.report, f"{self.path_name}-r{self.round_idx}-{key}.log").write_text(
            content, encoding="utf-8"
        )
        if err is not None:
            raise RuntimeError(f"{key}: {err}") from err
        return stdout

    def tcp(self, key: str, argv: Sequence[str]) -> NetBenchIperfTCP:
        v = parse_iperf_tcp(self._run_logged(key, argv))
        print(f"  {key:<12s} {v.recv_mbps:.1f} Mbps (retx={v.retransmits})", file=sys.stderr)
        return v

    def udp(self, key: str, argv: Sequence[str]) -> NetBenchIperfUDP:
        v = parse_iperf_udp(self._run_logged(key, argv))
        print(
            f"  {key:<12s} {v.recv_mbps:.1f} Mbps / {v.pps_recv / 1e3:.1f}k PPS "
            f"(loss={v.lost_percent:.1f}%)",
            file=sys.stderr,
        )
        return v

    def rr(self, key: str, argv: Sequence[str]) -> NetBenchNetperfRR:
        v = parse_netperf_rr(self._run_logged(key, argv))
        print(
            f"  {key:<12s} {v.tps:.0f} TPS (mean={v.mean_us:.1f}us, p99={v.p99_us:.0f}us)",
            file=sys.stderr,
        )
        return v

    def crr(self, key: str, argv: Sequence[str]) -> NetBenchNetperfCRR:
        v = parse_netperf_crr(self._run_logged(key, argv))
        print(f"  {key:<12s} {v.tps:.0f} TPS (mean={v.mean_us:.1f}us)", file=sys.stderr)
        return v

    def run_full(self, server_ip: str, iperf_port: int, netperf_port: int) -> NetBenchPathResult:
        dur, crr_dur = str(self.host.duration), str(self.host.crr_duration)
        ip = ["iperf3", "-c", server_ip, "-p", str(iperf_port)]
        np = ["netperf", "-H", server_ip, "-p", str(netperf_port)]
        return NetBenchPathResult(
            tcp_1s_tx=self.tcp("tcp_1s_tx", [*ip, "-t", dur, "-J"]),
            tcp_1s_rx=self.tcp("tcp_1s_rx", [*ip, "-t", dur, "-R", "-J"]),
            tcp_4s_tx=self.tcp("tcp_4s_tx", [*ip, "-t", dur, "-P", "4", "-J"]),
            udp_1400_tx=self.udp(
                "udp_1400_tx", [*ip, "-u", "-b", "0", "-l", "1400", "-t", dur, "-J"]
            ),
            udp_64_tx=self.udp("udp_64_tx", [*ip, "-u", "-b", "0", "-l", "64", "-t", dur, "-J"]),
            tcp_rr=self.rr("tcp_rr", [*np, "-t", "TCP_RR", "-l", dur, "--", "-o", _RR_COLS]),
            udp_rr=self.rr("udp_rr", [*np, "-t", "UDP_RR", "-l", dur, "--", "-o", _RR_COLS]),
            tcp_crr=self.crr(
                "tcp_crr", [*np, "-t", "TCP_CRR", "-l", crr_dur, "--", "-o", _CRR_COLS]
            ),
        )


def _run_published_port_suite(host: NetBenchHost, round_idx: int) -> NetBenchPathResult:
    assert host.docker is not None
    bindings = {
        "15231/tcp": [{"HostIp": "127.0.0.1", "HostPort": "15231"}],
        "15231/udp": [{"HostIp": "127.0.0.1", "HostPort": "15231"}],
    }
    cid = host.start_sleep_container("bridge", bindings)
    try:
        host.docker.exec_container_detached(cid, ["/bin/iperf3", "-s", "-p", "15231"])
        time.sleep(1.5)
        runner = _SuiteRunner(host, "host_to_bridge_pub", round_idx, host.native_exec())
        ip = ["iperf3", "-c", "127.0.0.1", "-p", "15231"]
        dur = str(host.duration)
        return NetBenchPathResult(
            tcp_1s_tx=runner.tcp("tcp_1s_tx", [*ip, "-t", dur, "-J"]),
            tcp_1s_rx=runner.tcp("tcp_1s_rx", [*ip, "-t", dur, "-R", "-J"]),
            udp_1400_tx=runner.udp(
                "udp_1400_tx", [*ip, "-u", "-b", "0", "-l", "1400", "-t", dur, "-J"]
            ),
        )
    finally:
        host.docker.remove_container(cid)


_SANDBOX_ANNOTATIONS: Mapping[str, str] = {"dev.gvisor.flag.network": "sandbox"}


def run_netbench_path(host: NetBenchHost, path_name: str, round_idx: int) -> NetBenchPathResult:
    print(f"\n=== netbench [{path_name}] round {round_idx} ===", file=sys.stderr)
    if path_name == "native_lo":
        host.start_host_servers("127.0.0.1", 15201, 12865)
        try:
            return _SuiteRunner(host, path_name, round_idx, host.native_exec()).run_full(
                "127.0.0.1", 15201, 12865
            )
        finally:
            host.stop_host_servers()
    assert host.docker is not None
    if path_name == "guest_lo":
        # Use sandbox netstack so eth0 satisfies glibc AI_ADDRCONFIG in netperf
        # while all traffic runs over netstack 127.0.0.1.
        cid = host.start_sleep_container("host", annotations=_SANDBOX_ANNOTATIONS)
        try:
            _start_container_servers(host.docker, cid, "127.0.0.1", 15211, 12871)
            return _SuiteRunner(host, path_name, round_idx, host.container_exec(cid)).run_full(
                "127.0.0.1", 15211, 12871
            )
        finally:
            host.docker.remove_container(cid)
    if path_name in ("host_to_host", "sandbox_to_host", "bridge_to_host"):
        net_mode = "bridge" if path_name == "bridge_to_host" else "host"
        ann = _SANDBOX_ANNOTATIONS if path_name == "sandbox_to_host" else None
        host.start_host_servers(host.host_local_ip, 15202, 12866)
        try:
            cid = host.start_sleep_container(net_mode, annotations=ann)
            try:
                return _SuiteRunner(host, path_name, round_idx, host.container_exec(cid)).run_full(
                    host.host_local_ip, 15202, 12866
                )
            finally:
                host.docker.remove_container(cid)
        finally:
            host.stop_host_servers()
    if path_name == "bridge_c2c":
        srv_cid = host.start_sleep_container("bridge")
        try:
            srv_ip = host.docker.container_ip(srv_cid)
            _start_container_servers(host.docker, srv_cid, "", 15221, 12881)
            cli_cid = host.start_sleep_container("bridge")
            try:
                return _SuiteRunner(
                    host, "bridge_c2c", round_idx, host.container_exec(cli_cid)
                ).run_full(srv_ip, 15221, 12881)
            finally:
                host.docker.remove_container(cli_cid)
        finally:
            host.docker.remove_container(srv_cid)
    if path_name == "host_to_bridge_pub":
        return _run_published_port_suite(host, round_idx)
    raise ValueError(f"unknown path {path_name!r}")


def _sample_app_ticks(host: NetBenchHost) -> dict[int, ProcTick]:
    assert host.ws is not None
    if not host.app_uid:
        raise RuntimeError(f"cannot sample app CPU ticks: failed to resolve UID for {APP_PACKAGE}")
    script = (
        f"for pid in $(ps -u {host.app_uid} -o PID= 2>/dev/null; "
        f"cat {host.ws.path('srv.pids')} 2>/dev/null); do "
        '  [ -r /proc/$pid/stat ] && echo "$pid|$(cat /proc/$pid/comm)|$(cat /proc/$pid/stat)"; '
        "done; true"
    )
    return parse_proc_ticks(host.ws.adb.shell("sh", "-c", script))


def _profile_one_tcp(
    host: NetBenchHost,
    net_mode: str,
    server_ip: str,
    port: int,
    dur: str,
    annotations: Mapping[str, str] | None = None,
) -> NetBenchCPUProfile:
    assert host.docker is not None
    cid = host.start_sleep_container(net_mode, annotations=annotations)
    try:
        before = _sample_app_ticks(host)
        t0 = time.monotonic()
        stdout, _ = host.docker.exec_container(
            cid,
            ["iperf3", "-c", server_ip, "-p", str(port), "-t", dur, "-J"],
            timeout=float(max(host.duration * 6, 45)),
        )
        wall = time.monotonic() - t0
        after = _sample_app_ticks(host)
        return NetBenchCPUProfile(
            recv_mbps=parse_iperf_tcp(stdout).recv_mbps,
            wall_s=round(wall, 2),
            procs=diff_proc_cpu(before, after, wall),
        )
    finally:
        host.docker.remove_container(cid)


def collect_netbench_cpu_profiles(host: NetBenchHost) -> dict[str, NetBenchCPUProfile]:
    assert host.docker is not None
    profiles: dict[str, NetBenchCPUProfile] = {}
    dur = str(max(host.duration, 5))
    if (
        "host_to_host" in host.paths
        or "sandbox_to_host" in host.paths
        or "bridge_to_host" in host.paths
    ):
        host.start_host_servers(host.host_local_ip, 15202, 12866)
        try:
            for path_name, net_mode, ann in (
                ("host_to_host", "host", None),
                ("sandbox_to_host", "host", _SANDBOX_ANNOTATIONS),
                ("bridge_to_host", "bridge", None),
            ):
                if path_name in host.paths:
                    profiles[f"{path_name}_tcp_tx"] = _profile_one_tcp(
                        host, net_mode, host.host_local_ip, 15202, dur, annotations=ann
                    )
        finally:
            host.stop_host_servers()
    if "bridge_c2c" in host.paths:
        srv_cid = host.start_sleep_container("bridge")
        try:
            srv_ip = host.docker.container_ip(srv_cid)
            _start_container_servers(host.docker, srv_cid, "", 15221, 12881)
            profiles["bridge_c2c_tcp_tx"] = _profile_one_tcp(host, "bridge", srv_ip, 15221, dur)
        finally:
            host.docker.remove_container(srv_cid)
    return profiles
