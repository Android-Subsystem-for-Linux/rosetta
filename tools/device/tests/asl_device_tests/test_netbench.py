"""Tests for netbench path parsing, iperf3/netperf parsers, CPU ticks, and summaries."""

from __future__ import annotations

import re

import pytest

from asl_device.bench.net_parse import (
    NETBENCH_ALL_PATHS,
    NetBenchCPUProfile,
    NetBenchIperfTCP,
    NetBenchNetperfRR,
    NetBenchPathResult,
    aggregate_path_rounds,
    diff_proc_cpu,
    format_netbench_summary,
    parse_iperf_tcp,
    parse_iperf_udp,
    parse_netperf_crr,
    parse_netperf_rr,
    parse_proc_ticks,
)
from asl_device.cli_types import CsvChoice


def _norm_ws(text: str) -> str:
    return "\n".join(re.sub(r" +", " ", line) for line in text.splitlines())


def test_parse_netbench_paths() -> None:
    paths = CsvChoice(NETBENCH_ALL_PATHS, label="netbench path", allow_all=True)
    assert paths.parse("all") == list(NETBENCH_ALL_PATHS)
    assert paths.parse("native_lo, bridge_to_host , native_lo") == [
        "native_lo",
        "bridge_to_host",
    ]
    with pytest.raises(ValueError, match="unknown netbench path"):
        paths.parse("bogus")


def test_parse_iperf_tcp_and_udp() -> None:
    tcp_raw = (
        '{"end":{"sum_sent":{"bits_per_second":222690000,"retransmits":3},'
        '"sum_received":{"bits_per_second":219820000},'
        '"cpu_utilization_percent":{"host_total":53.4,"remote_total":11.4}}}'
    )
    tcp = parse_iperf_tcp(tcp_raw)
    assert tcp.send_mbps == 222.69
    assert tcp.recv_mbps == 219.82
    assert tcp.retransmits == 3
    assert tcp.host_cpu_pct == 53.4

    udp_raw = (
        '{"end":{"sum_sent":{"seconds":5.0,"bits_per_second":699430000,"packets":312570},'
        '"sum_received":{"seconds":5.0,"bits_per_second":149530000,"lost_packets":244881,'
        '"lost_percent":78.34,"jitter_ms":0.037},'
        '"cpu_utilization_percent":{"host_total":95.8,"remote_total":8.2}}}'
    )
    udp = parse_iperf_udp(udp_raw)
    assert udp.recv_mbps == 149.53
    assert udp.lost_percent == 78.34
    assert udp.pps_recv == 13537.8


def test_parse_netperf_rr_and_crr() -> None:
    rr_raw = "MIGRATED TCP REQUEST/RESPONSE TEST\nThroughput,Mean,P50,P90,P99\n2911.72,341.23,314,416,702\n"
    rr = parse_netperf_rr(rr_raw)
    assert rr.tps == 2911.72
    assert rr.mean_us == 341.23
    assert rr.p99_us == 702.0

    crr_raw = "MIGRATED TCP CRR TEST\nThroughput,Mean,P99\n452.46,2202.83,4100\n"
    crr = parse_netperf_crr(crr_raw)
    assert crr.tps == 452.46
    assert crr.mean_us == 2202.83
    assert crr.p99_us == 4100.0


def test_proc_tick_diff_and_summary() -> None:
    before = parse_proc_ticks("25516|dockerd|25516 (dockerd) S 1 1 0 0 0 0 0 0 0 0 100 50 0 0\n")
    after = parse_proc_ticks("25516|dockerd|25516 (dockerd) S 1 1 0 0 0 0 0 0 0 0 600 400 0 0\n")
    rows = diff_proc_cpu(before, after, 5.0)
    assert len(rows) == 1
    assert rows[0].user_pct == 100.0
    assert rows[0].sys_pct == 70.0
    assert rows[0].total_pct == 170.0

    agg = aggregate_path_rounds(
        [
            NetBenchPathResult(
                tcp_1s_tx=NetBenchIperfTCP(0, 100, 0, 0, 0),
                tcp_rr=NetBenchNetperfRR(1000, 1000, 0, 0, 2000),
            ),
            NetBenchPathResult(
                tcp_1s_tx=NetBenchIperfTCP(0, 300, 0, 0, 0),
                tcp_rr=NetBenchNetperfRR(3000, 300, 0, 0, 600),
            ),
            NetBenchPathResult(
                tcp_1s_tx=NetBenchIperfTCP(0, 200, 0, 0, 0),
                tcp_rr=NetBenchNetperfRR(2000, 500, 0, 0, 900),
            ),
        ]
    )
    assert agg.tcp_1s_tx is not None and agg.tcp_1s_tx.recv_mbps == 200.0
    assert agg.tcp_rr is not None and agg.tcp_rr.tps == 2000.0

    md = _norm_ws(
        format_netbench_summary(
            ["native_lo"],
            {"native_lo": agg},
            {"bridge_to_host_tcp_tx": NetBenchCPUProfile(recv_mbps=220.0, wall_s=5.0, procs=rows)},
        )
    )
    assert "| TCP 1s TX (Mbps) | 200.0 (0 retx) |" in md
    assert "dockerd" in md
