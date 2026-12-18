package main

import (
	"strings"
	"testing"
)

func TestParseNetBenchPaths(t *testing.T) {
	all, err := parseNetBenchPaths("all")
	if err != nil || len(all) != len(netBenchAllPaths) {
		t.Fatalf("parseNetBenchPaths(all) = (%v, %v)", all, err)
	}
	sub, err := parseNetBenchPaths("native_lo, bridge_to_host , native_lo")
	if err != nil || len(sub) != 2 || sub[0] != "native_lo" || sub[1] != "bridge_to_host" {
		t.Fatalf("parseNetBenchPaths(subset) = (%v, %v)", sub, err)
	}
	if _, err := parseNetBenchPaths("bogus"); err == nil {
		t.Fatal("expected error for unknown path")
	}
}

func TestParseIperfTCPAndUDP(t *testing.T) {
	tcpRaw := `{"end":{"sum_sent":{"bits_per_second":222690000,"retransmits":3},"sum_received":{"bits_per_second":219820000},"cpu_utilization_percent":{"host_total":53.4,"remote_total":11.4}}}`
	tcp, err := parseIperfTCP(tcpRaw)
	if err != nil {
		t.Fatalf("parseIperfTCP: %v", err)
	}
	if tcp.SendMbps != 222.69 || tcp.RecvMbps != 219.82 || tcp.Retransmits != 3 || tcp.HostCPUPct != 53.4 {
		t.Fatalf("unexpected tcp result: %+v", tcp)
	}

	udpRaw := `{"end":{"sum_sent":{"seconds":5.0,"bits_per_second":699430000,"packets":312570},"sum_received":{"seconds":5.0,"bits_per_second":149530000,"lost_packets":244881,"lost_percent":78.34,"jitter_ms":0.037},"cpu_utilization_percent":{"host_total":95.8,"remote_total":8.2}}}`
	udp, err := parseIperfUDP(udpRaw)
	if err != nil {
		t.Fatalf("parseIperfUDP: %v", err)
	}
	if udp.RecvMbps != 149.53 || udp.LostPercent != 78.34 || udp.PPSRecv != 13537.8 {
		t.Fatalf("unexpected udp result: %+v", udp)
	}
}

func TestParseNetperfRRAndCRR(t *testing.T) {
	rrRaw := "MIGRATED TCP REQUEST/RESPONSE TEST\nThroughput,Mean,P50,P90,P99\n2911.72,341.23,314,416,702\n"
	rr, err := parseNetperfRR(rrRaw)
	if err != nil {
		t.Fatalf("parseNetperfRR: %v", err)
	}
	if rr.TPS != 2911.72 || rr.MeanUs != 341.23 || rr.P99Us != 702 {
		t.Fatalf("unexpected rr: %+v", rr)
	}

	crrRaw := "MIGRATED TCP CRR TEST\nThroughput,Mean,P99\n452.46,2202.83,4100\n"
	crr, err := parseNetperfCRR(crrRaw)
	if err != nil {
		t.Fatalf("parseNetperfCRR: %v", err)
	}
	if crr.TPS != 452.46 || crr.MeanUs != 2202.83 || crr.P99Us != 4100 {
		t.Fatalf("unexpected crr: %+v", crr)
	}
}

func TestProcTickDiffAndSummary(t *testing.T) {
	before := parseProcTicks("25516|dockerd|25516 (dockerd) S 1 1 0 0 0 0 0 0 0 0 100 50 0 0\n")
	after := parseProcTicks("25516|dockerd|25516 (dockerd) S 1 1 0 0 0 0 0 0 0 0 600 400 0 0\n")
	rows := diffProcCPU(before, after, 5.0)
	if len(rows) != 1 || rows[0].UserPct != 100 || rows[0].SysPct != 70 || rows[0].TotalPct != 170 {
		t.Fatalf("unexpected cpu rows: %+v", rows)
	}

	agg := aggregatePathRounds([]netBenchPathResult{
		{TCP1STX: &netBenchIperfTCP{RecvMbps: 100}, TCPRR: &netBenchNetperfRR{TPS: 1000, MeanUs: 1000, P99Us: 2000}},
		{TCP1STX: &netBenchIperfTCP{RecvMbps: 300}, TCPRR: &netBenchNetperfRR{TPS: 3000, MeanUs: 300, P99Us: 600}},
		{TCP1STX: &netBenchIperfTCP{RecvMbps: 200}, TCPRR: &netBenchNetperfRR{TPS: 2000, MeanUs: 500, P99Us: 900}},
	})
	if agg.TCP1STX.RecvMbps != 200 || agg.TCPRR.TPS != 2000 {
		t.Fatalf("unexpected median aggregation: %+v", agg)
	}

	md := formatNetBenchSummary([]string{"native_lo"}, map[string]netBenchPathResult{"native_lo": agg}, map[string]netBenchCPUProfile{
		"bridge_to_host_tcp_tx": {RecvMbps: 220, WallSec: 5.0, Procs: rows},
	})
	if !strings.Contains(md, "| TCP 1s TX (Mbps) | 200.0 (0 retx) |") || !strings.Contains(md, "dockerd") {
		t.Fatalf("unexpected markdown summary:\n%s", md)
	}
}
