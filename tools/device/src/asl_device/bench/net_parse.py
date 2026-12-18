"""Network benchmark output parsers, CPU tick attribution, aggregation, and summary rendering."""

from __future__ import annotations

import json
import math
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from typing import Any

from ..core.stats import calc_median, render_markdown_table

NETBENCH_ALL_PATHS: tuple[str, ...] = (
    "native_lo",
    "guest_lo",
    "sandbox_to_host",
    "bridge_to_host",
    "bridge_c2c",
    "host_to_bridge_pub",
)


def _round_half_away(val: float, places: int) -> float:
    factor = 10.0**places
    scaled = val * factor
    rounded = math.floor(scaled + 0.5) if scaled >= 0 else math.ceil(scaled - 0.5)
    return rounded / factor


@dataclass(frozen=True)
class NetBenchIperfTCP:
    send_mbps: float
    recv_mbps: float
    retransmits: int
    host_cpu_pct: float
    remote_cpu_pct: float

    def to_json(self) -> dict[str, Any]:
        return {
            "send_mbps": self.send_mbps,
            "recv_mbps": self.recv_mbps,
            "retransmits": self.retransmits,
            "host_cpu_pct": self.host_cpu_pct,
            "remote_cpu_pct": self.remote_cpu_pct,
        }


@dataclass(frozen=True)
class NetBenchIperfUDP:
    send_mbps: float
    recv_mbps: float
    sent_packets: int
    lost_packets: int
    lost_percent: float
    jitter_ms: float
    pps_sent: float
    pps_recv: float
    host_cpu_pct: float
    remote_cpu_pct: float

    def to_json(self) -> dict[str, Any]:
        return {
            "send_mbps": self.send_mbps,
            "recv_mbps": self.recv_mbps,
            "sent_packets": self.sent_packets,
            "lost_packets": self.lost_packets,
            "lost_percent": self.lost_percent,
            "jitter_ms": self.jitter_ms,
            "pps_sent": self.pps_sent,
            "pps_recv": self.pps_recv,
            "host_cpu_pct": self.host_cpu_pct,
            "remote_cpu_pct": self.remote_cpu_pct,
        }


@dataclass(frozen=True)
class NetBenchNetperfRR:
    tps: float
    mean_us: float
    p50_us: float
    p90_us: float
    p99_us: float

    def to_json(self) -> dict[str, Any]:
        return {
            "tps": self.tps,
            "mean_us": self.mean_us,
            "p50_us": self.p50_us,
            "p90_us": self.p90_us,
            "p99_us": self.p99_us,
        }


@dataclass(frozen=True)
class NetBenchNetperfCRR:
    tps: float
    mean_us: float
    p99_us: float

    def to_json(self) -> dict[str, Any]:
        return {"tps": self.tps, "mean_us": self.mean_us, "p99_us": self.p99_us}


@dataclass
class NetBenchPathResult:
    tcp_1s_tx: NetBenchIperfTCP | None = None
    tcp_1s_rx: NetBenchIperfTCP | None = None
    tcp_4s_tx: NetBenchIperfTCP | None = None
    udp_1400_tx: NetBenchIperfUDP | None = None
    udp_64_tx: NetBenchIperfUDP | None = None
    tcp_rr: NetBenchNetperfRR | None = None
    udp_rr: NetBenchNetperfRR | None = None
    tcp_crr: NetBenchNetperfCRR | None = None

    def to_json(self) -> dict[str, Any]:
        out: dict[str, Any] = {}
        for key, val in (
            ("tcp_1s_tx", self.tcp_1s_tx),
            ("tcp_1s_rx", self.tcp_1s_rx),
            ("tcp_4s_tx", self.tcp_4s_tx),
            ("udp_1400_tx", self.udp_1400_tx),
            ("udp_64_tx", self.udp_64_tx),
            ("tcp_rr", self.tcp_rr),
            ("udp_rr", self.udp_rr),
            ("tcp_crr", self.tcp_crr),
        ):
            if val is not None:
                out[key] = val.to_json()
        return out


@dataclass(frozen=True)
class NetBenchProcCPU:
    pid: int
    comm: str
    user_pct: float
    sys_pct: float
    total_pct: float

    def to_json(self) -> dict[str, Any]:
        return {
            "pid": self.pid,
            "comm": self.comm,
            "user_pct": self.user_pct,
            "sys_pct": self.sys_pct,
            "total_pct": self.total_pct,
        }


@dataclass(frozen=True)
class NetBenchCPUProfile:
    recv_mbps: float
    wall_s: float
    procs: list[NetBenchProcCPU]

    def to_json(self) -> dict[str, Any]:
        return {
            "recv_mbps": self.recv_mbps,
            "wall_s": self.wall_s,
            "procs": [p.to_json() for p in self.procs],
        }


@dataclass(frozen=True)
class ProcTick:
    comm: str
    utime: int
    stime: int


def parse_netbench_paths(raw: str) -> list[str]:
    trimmed = raw.strip()
    if not trimmed or trimmed == "all":
        return list(NETBENCH_ALL_PATHS)
    out: list[str] = []
    seen: set[str] = set()
    for item in trimmed.split(","):
        p = item.strip()
        if not p:
            continue
        if p not in NETBENCH_ALL_PATHS:
            raise ValueError(
                f"unknown netbench path {p!r} (valid: {', '.join(NETBENCH_ALL_PATHS)})"
            )
        if p not in seen:
            seen.add(p)
            out.append(p)
    if not out:
        raise ValueError("no netbench paths selected")
    return out


def truncate_str(text: str, max_len: int) -> str:
    s = text.strip()
    return s if len(s) <= max_len else s[:max_len] + "..."


def _decode_iperf_json(raw: str) -> dict[str, Any]:
    start = raw.find("{")
    end = raw.rfind("}")
    if start < 0 or end <= start:
        raise ValueError(f"no JSON object found in output: {truncate_str(raw, 240)!r}")
    try:
        doc: dict[str, Any] = json.loads(raw[start : end + 1])
    except json.JSONDecodeError as exc:
        raise ValueError(f"decode iperf3 JSON: {exc}") from exc
    err = doc.get("error")
    if err:
        raise ValueError(f"iperf3 error: {err}")
    return doc


def parse_iperf_tcp(raw: str) -> NetBenchIperfTCP:
    doc = _decode_iperf_json(raw)
    end = doc.get("end") or {}
    sent = end.get("sum_sent")
    recv = end.get("sum_received")
    if not isinstance(sent, dict) or not isinstance(recv, dict):
        raise ValueError("iperf3 TCP JSON missing sum_sent/sum_received")
    cpu = end.get("cpu_utilization_percent") or {}
    return NetBenchIperfTCP(
        send_mbps=_round_half_away(float(sent.get("bits_per_second", 0.0)) / 1e6, 2),
        recv_mbps=_round_half_away(float(recv.get("bits_per_second", 0.0)) / 1e6, 2),
        retransmits=int(sent.get("retransmits", 0)),
        host_cpu_pct=_round_half_away(float(cpu.get("host_total", 0.0)), 1),
        remote_cpu_pct=_round_half_away(float(cpu.get("remote_total", 0.0)), 1),
    )


def parse_iperf_udp(raw: str) -> NetBenchIperfUDP:
    doc = _decode_iperf_json(raw)
    end = doc.get("end") or {}
    sent = end.get("sum_sent") or end.get("sum")
    recv = end.get("sum_received") or end.get("sum")
    if not isinstance(sent, dict) or not isinstance(recv, dict):
        raise ValueError("iperf3 UDP JSON missing sum statistics")
    cpu = end.get("cpu_utilization_percent") or {}
    sent_sec = max(float(sent.get("seconds", 0.0)), 0.001)
    recv_sec = max(float(recv.get("seconds", 0.0)), 0.001)
    sent_pkts = int(sent.get("packets", 0))
    lost_pkts = int(recv.get("lost_packets", 0))
    delivered_pkts = max(sent_pkts - lost_pkts, 0)
    return NetBenchIperfUDP(
        send_mbps=_round_half_away(float(sent.get("bits_per_second", 0.0)) / 1e6, 2),
        recv_mbps=_round_half_away(float(recv.get("bits_per_second", 0.0)) / 1e6, 2),
        sent_packets=sent_pkts,
        lost_packets=lost_pkts,
        lost_percent=_round_half_away(float(recv.get("lost_percent", 0.0)), 2),
        jitter_ms=_round_half_away(float(recv.get("jitter_ms", 0.0)), 3),
        pps_sent=_round_half_away(float(sent_pkts) / sent_sec, 1),
        pps_recv=_round_half_away(float(delivered_pkts) / recv_sec, 1),
        host_cpu_pct=_round_half_away(float(cpu.get("host_total", 0.0)), 1),
        remote_cpu_pct=_round_half_away(float(cpu.get("remote_total", 0.0)), 1),
    )


def _parse_netperf_csv_line(raw: str, count: int) -> list[float]:
    for line in reversed(raw.splitlines()):
        stripped = line.strip()
        if not stripped:
            continue
        parts = stripped.split(",")
        if len(parts) != count:
            continue
        try:
            return [float(part.strip()) for part in parts]
        except ValueError:
            continue
    raise ValueError(f"no {count}-field CSV row in netperf output: {truncate_str(raw, 240)!r}")


def parse_netperf_rr(raw: str) -> NetBenchNetperfRR:
    vals = _parse_netperf_csv_line(raw, 5)
    return NetBenchNetperfRR(
        tps=_round_half_away(vals[0], 2),
        mean_us=_round_half_away(vals[1], 2),
        p50_us=_round_half_away(vals[2], 1),
        p90_us=_round_half_away(vals[3], 1),
        p99_us=_round_half_away(vals[4], 1),
    )


def parse_netperf_crr(raw: str) -> NetBenchNetperfCRR:
    vals = _parse_netperf_csv_line(raw, 3)
    return NetBenchNetperfCRR(
        tps=_round_half_away(vals[0], 2),
        mean_us=_round_half_away(vals[1], 2),
        p99_us=_round_half_away(vals[2], 1),
    )


def parse_proc_ticks(raw: str) -> dict[int, ProcTick]:
    out: dict[int, ProcTick] = {}
    for line in raw.splitlines():
        parts = line.strip().split("|", 2)
        if len(parts) != 3:
            continue
        try:
            pid = int(parts[0], 10)
        except ValueError:
            continue
        stat_str = parts[2]
        rp = stat_str.rfind(")")
        if rp < 0 or rp + 2 >= len(stat_str):
            continue
        fields = stat_str[rp + 2 :].split()
        if len(fields) < 13:
            continue
        try:
            utime = int(fields[11], 10)
            stime = int(fields[12], 10)
        except ValueError:
            continue
        out[pid] = ProcTick(comm=parts[1], utime=utime, stime=stime)
    return out


def diff_proc_cpu(
    before: Mapping[int, ProcTick],
    after: Mapping[int, ProcTick],
    wall_seconds: float,
) -> list[NetBenchProcCPU]:
    """Convert Linux USER_HZ (100 ticks/s) deltas over wall_seconds into per-process CPU%."""
    if wall_seconds <= 0:
        return []
    rows: list[NetBenchProcCPU] = []
    for pid, cur in after.items():
        prev = before.get(pid)
        du = max(cur.utime - (prev.utime if prev else 0), 0)
        ds = max(cur.stime - (prev.stime if prev else 0), 0)
        tot = du + ds
        if tot < 2:
            continue
        rows.append(
            NetBenchProcCPU(
                pid=pid,
                comm=cur.comm,
                user_pct=_round_half_away(du / wall_seconds, 1),
                sys_pct=_round_half_away(ds / wall_seconds, 1),
                total_pct=_round_half_away(tot / wall_seconds, 1),
            )
        )
    rows.sort(key=lambda r: (-r.total_pct, r.pid))
    return rows


def _median_tcp(
    rounds: Sequence[NetBenchPathResult],
    getter: Callable[[NetBenchPathResult], NetBenchIperfTCP | None],
) -> NetBenchIperfTCP | None:
    vals = [v for r in rounds if (v := getter(r)) is not None]
    if not vals:
        return None
    return NetBenchIperfTCP(
        send_mbps=_round_half_away(calc_median([v.send_mbps for v in vals]), 2),
        recv_mbps=_round_half_away(calc_median([v.recv_mbps for v in vals]), 2),
        retransmits=int(_round_half_away(calc_median([float(v.retransmits) for v in vals]), 0)),
        host_cpu_pct=_round_half_away(calc_median([v.host_cpu_pct for v in vals]), 1),
        remote_cpu_pct=_round_half_away(calc_median([v.remote_cpu_pct for v in vals]), 1),
    )


def _median_udp(
    rounds: Sequence[NetBenchPathResult],
    getter: Callable[[NetBenchPathResult], NetBenchIperfUDP | None],
) -> NetBenchIperfUDP | None:
    vals = [v for r in rounds if (v := getter(r)) is not None]
    if not vals:
        return None
    return NetBenchIperfUDP(
        send_mbps=_round_half_away(calc_median([v.send_mbps for v in vals]), 2),
        recv_mbps=_round_half_away(calc_median([v.recv_mbps for v in vals]), 2),
        sent_packets=int(_round_half_away(calc_median([float(v.sent_packets) for v in vals]), 0)),
        lost_packets=int(_round_half_away(calc_median([float(v.lost_packets) for v in vals]), 0)),
        lost_percent=_round_half_away(calc_median([v.lost_percent for v in vals]), 2),
        jitter_ms=_round_half_away(calc_median([v.jitter_ms for v in vals]), 3),
        pps_sent=_round_half_away(calc_median([v.pps_sent for v in vals]), 1),
        pps_recv=_round_half_away(calc_median([v.pps_recv for v in vals]), 1),
        host_cpu_pct=_round_half_away(calc_median([v.host_cpu_pct for v in vals]), 1),
        remote_cpu_pct=_round_half_away(calc_median([v.remote_cpu_pct for v in vals]), 1),
    )


def _median_rr(
    rounds: Sequence[NetBenchPathResult],
    getter: Callable[[NetBenchPathResult], NetBenchNetperfRR | None],
) -> NetBenchNetperfRR | None:
    vals = [v for r in rounds if (v := getter(r)) is not None]
    if not vals:
        return None
    return NetBenchNetperfRR(
        tps=_round_half_away(calc_median([v.tps for v in vals]), 2),
        mean_us=_round_half_away(calc_median([v.mean_us for v in vals]), 2),
        p50_us=_round_half_away(calc_median([v.p50_us for v in vals]), 1),
        p90_us=_round_half_away(calc_median([v.p90_us for v in vals]), 1),
        p99_us=_round_half_away(calc_median([v.p99_us for v in vals]), 1),
    )


def _median_crr(
    rounds: Sequence[NetBenchPathResult],
    getter: Callable[[NetBenchPathResult], NetBenchNetperfCRR | None],
) -> NetBenchNetperfCRR | None:
    vals = [v for r in rounds if (v := getter(r)) is not None]
    if not vals:
        return None
    return NetBenchNetperfCRR(
        tps=_round_half_away(calc_median([v.tps for v in vals]), 2),
        mean_us=_round_half_away(calc_median([v.mean_us for v in vals]), 2),
        p99_us=_round_half_away(calc_median([v.p99_us for v in vals]), 1),
    )


def aggregate_path_rounds(rounds: Sequence[NetBenchPathResult]) -> NetBenchPathResult:
    if not rounds:
        return NetBenchPathResult()
    if len(rounds) == 1:
        return rounds[0]
    return NetBenchPathResult(
        tcp_1s_tx=_median_tcp(rounds, lambda r: r.tcp_1s_tx),
        tcp_1s_rx=_median_tcp(rounds, lambda r: r.tcp_1s_rx),
        tcp_4s_tx=_median_tcp(rounds, lambda r: r.tcp_4s_tx),
        udp_1400_tx=_median_udp(rounds, lambda r: r.udp_1400_tx),
        udp_64_tx=_median_udp(rounds, lambda r: r.udp_64_tx),
        tcp_rr=_median_rr(rounds, lambda r: r.tcp_rr),
        udp_rr=_median_rr(rounds, lambda r: r.udp_rr),
        tcp_crr=_median_crr(rounds, lambda r: r.tcp_crr),
    )


def _fmt_tcp(v: NetBenchIperfTCP | None) -> str:
    return "—" if v is None else f"{v.recv_mbps:.1f} ({v.retransmits} retx)"


def _fmt_udp1400(v: NetBenchIperfUDP | None) -> str:
    if v is None:
        return "—"
    return f"{v.recv_mbps:.1f} Mbps / {v.pps_recv / 1e3:.1f}k PPS ({v.lost_percent:.1f}% loss)"


def _fmt_udp64(v: NetBenchIperfUDP | None) -> str:
    return "—" if v is None else f"{v.pps_recv / 1e3:.1f}k PPS ({v.lost_percent:.1f}% loss)"


def _fmt_rr(v: NetBenchNetperfRR | None) -> str:
    return "—" if v is None else f"{v.tps:.0f} / {v.mean_us:.1f} us / {v.p99_us:.0f} us"


def _fmt_crr(v: NetBenchNetperfCRR | None) -> str:
    return "—" if v is None else f"{v.tps:.0f} / {v.mean_us:.1f} us"


def format_netbench_summary(
    paths: Sequence[str],
    results: Mapping[str, NetBenchPathResult],
    profiles: Mapping[str, NetBenchCPUProfile] | None = None,
) -> str:
    row_specs: tuple[tuple[str, Callable[[NetBenchPathResult], str]], ...] = (
        ("TCP 1s TX (Mbps)", lambda r: _fmt_tcp(r.tcp_1s_tx)),
        ("TCP 1s RX (Mbps)", lambda r: _fmt_tcp(r.tcp_1s_rx)),
        ("TCP 4s TX (Mbps)", lambda r: _fmt_tcp(r.tcp_4s_tx)),
        ("UDP 1400B RX", lambda r: _fmt_udp1400(r.udp_1400_tx)),
        ("UDP 64B RX", lambda r: _fmt_udp64(r.udp_64_tx)),
        ("TCP_RR (TPS / mean / P99)", lambda r: _fmt_rr(r.tcp_rr)),
        ("UDP_RR (TPS / mean / P99)", lambda r: _fmt_rr(r.udp_rr)),
        ("TCP_CRR (TPS / mean)", lambda r: _fmt_crr(r.tcp_crr)),
    )
    rows = [
        [label, *(fmt(results.get(p, NetBenchPathResult())) for p in paths)]
        for label, fmt in row_specs
    ]
    out = render_markdown_table(
        ["Metric", *paths],
        rows,
        colalign=("left", *("right" for _ in paths)),
    )
    if profiles:
        lines = ["", "### Per-process CPU Breakdown (TCP 1s TX)", ""]
        for name in sorted(profiles):
            prof = profiles[name]
            lines.append(f"- **{name}** ({prof.recv_mbps:.1f} Mbps, {prof.wall_s:.2f}s):")
            for proc in prof.procs[:6]:
                lines.append(
                    f"  - `pid={proc.pid} {proc.comm}`: total={proc.total_pct:.1f}% "
                    f"(user={proc.user_pct:.1f}%, sys={proc.sys_pct:.1f}%)"
                )
        out += "\n" + "\n".join(lines)
    return out
