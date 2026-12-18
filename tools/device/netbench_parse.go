package main

import (
	"encoding/json"
	"fmt"
	"math"
	"slices"
	"strconv"
	"strings"
)

var netBenchAllPaths = []string{
	"native_lo",
	"guest_lo",
	"sandbox_to_host",
	"bridge_to_host",
	"bridge_c2c",
	"host_to_bridge_pub",
}

type netBenchIperfTCP struct {
	SendMbps     float64 `json:"send_mbps"`
	RecvMbps     float64 `json:"recv_mbps"`
	Retransmits  int     `json:"retransmits"`
	HostCPUPct   float64 `json:"host_cpu_pct"`
	RemoteCPUPct float64 `json:"remote_cpu_pct"`
}

type netBenchIperfUDP struct {
	SendMbps     float64 `json:"send_mbps"`
	RecvMbps     float64 `json:"recv_mbps"`
	SentPackets  int     `json:"sent_packets"`
	LostPackets  int     `json:"lost_packets"`
	LostPercent  float64 `json:"lost_percent"`
	JitterMs     float64 `json:"jitter_ms"`
	PPSSent      float64 `json:"pps_sent"`
	PPSRecv      float64 `json:"pps_recv"`
	HostCPUPct   float64 `json:"host_cpu_pct"`
	RemoteCPUPct float64 `json:"remote_cpu_pct"`
}

type netBenchNetperfRR struct {
	TPS    float64 `json:"tps"`
	MeanUs float64 `json:"mean_us"`
	P50Us  float64 `json:"p50_us"`
	P90Us  float64 `json:"p90_us"`
	P99Us  float64 `json:"p99_us"`
}

type netBenchNetperfCRR struct {
	TPS    float64 `json:"tps"`
	MeanUs float64 `json:"mean_us"`
	P99Us  float64 `json:"p99_us"`
}

type netBenchPathResult struct {
	TCP1STX   *netBenchIperfTCP   `json:"tcp_1s_tx,omitempty"`
	TCP1SRX   *netBenchIperfTCP   `json:"tcp_1s_rx,omitempty"`
	TCP4STX   *netBenchIperfTCP   `json:"tcp_4s_tx,omitempty"`
	UDP1400TX *netBenchIperfUDP   `json:"udp_1400_tx,omitempty"`
	UDP64TX   *netBenchIperfUDP   `json:"udp_64_tx,omitempty"`
	TCPRR     *netBenchNetperfRR  `json:"tcp_rr,omitempty"`
	UDPRR     *netBenchNetperfRR  `json:"udp_rr,omitempty"`
	TCPCRR    *netBenchNetperfCRR `json:"tcp_crr,omitempty"`
}

type netBenchProcCPU struct {
	PID      int     `json:"pid"`
	Comm     string  `json:"comm"`
	UserPct  float64 `json:"user_pct"`
	SysPct   float64 `json:"sys_pct"`
	TotalPct float64 `json:"total_pct"`
}

type netBenchCPUProfile struct {
	RecvMbps float64           `json:"recv_mbps"`
	WallSec  float64           `json:"wall_s"`
	Procs    []netBenchProcCPU `json:"procs"`
}

type netBenchReport struct {
	Paths    []string                        `json:"paths"`
	Rounds   map[string][]netBenchPathResult `json:"rounds"`
	Median   map[string]netBenchPathResult   `json:"median"`
	Profiles map[string]netBenchCPUProfile   `json:"cpu_profiles,omitempty"`
}

type procTick struct {
	comm  string
	utime int64
	stime int64
}

func parseNetBenchPaths(raw string) ([]string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" || trimmed == "all" {
		return slices.Clone(netBenchAllPaths), nil
	}
	var out []string
	seen := map[string]bool{}
	for item := range strings.SplitSeq(trimmed, ",") {
		p := strings.TrimSpace(item)
		if p == "" {
			continue
		}
		if !slices.Contains(netBenchAllPaths, p) {
			return nil, fmt.Errorf("unknown netbench path %q (valid: %s)", p, strings.Join(netBenchAllPaths, ", "))
		}
		if !seen[p] {
			seen[p] = true
			out = append(out, p)
		}
	}
	if len(out) == 0 {
		return nil, fmt.Errorf("no netbench paths selected")
	}
	return out, nil
}

func roundTo(val float64, places int) float64 {
	factor := math.Pow(10, float64(places))
	return math.Round(val*factor) / factor
}

func extractJSONPayload(raw string) ([]byte, error) {
	start := strings.IndexByte(raw, '{')
	end := strings.LastIndexByte(raw, '}')
	if start < 0 || end <= start {
		return nil, fmt.Errorf("no JSON object found in output: %q", truncateStr(raw, 240))
	}
	return []byte(raw[start : end+1]), nil
}

func truncateStr(s string, maxLen int) string {
	s = strings.TrimSpace(s)
	if len(s) <= maxLen {
		return s
	}
	return s[:maxLen] + "..."
}

type iperfJSONDoc struct {
	Error string `json:"error"`
	End   struct {
		SumSent     *iperfSummary `json:"sum_sent"`
		SumReceived *iperfSummary `json:"sum_received"`
		Sum         *iperfSummary `json:"sum"`
		CPU         struct {
			HostTotal   float64 `json:"host_total"`
			RemoteTotal float64 `json:"remote_total"`
		} `json:"cpu_utilization_percent"`
	} `json:"end"`
}

type iperfSummary struct {
	Seconds       float64 `json:"seconds"`
	BitsPerSecond float64 `json:"bits_per_second"`
	Retransmits   int     `json:"retransmits"`
	Packets       int     `json:"packets"`
	LostPackets   int     `json:"lost_packets"`
	LostPercent   float64 `json:"lost_percent"`
	JitterMs      float64 `json:"jitter_ms"`
}

func decodeIperfJSON(raw string) (iperfJSONDoc, error) {
	payload, err := extractJSONPayload(raw)
	if err != nil {
		return iperfJSONDoc{}, err
	}
	var doc iperfJSONDoc
	if err := json.Unmarshal(payload, &doc); err != nil {
		return iperfJSONDoc{}, fmt.Errorf("decode iperf3 JSON: %w", err)
	}
	if doc.Error != "" {
		return iperfJSONDoc{}, fmt.Errorf("iperf3 error: %s", doc.Error)
	}
	return doc, nil
}

func parseIperfTCP(raw string) (netBenchIperfTCP, error) {
	doc, err := decodeIperfJSON(raw)
	if err != nil {
		return netBenchIperfTCP{}, err
	}
	if doc.End.SumSent == nil || doc.End.SumReceived == nil {
		return netBenchIperfTCP{}, fmt.Errorf("iperf3 TCP JSON missing sum_sent/sum_received")
	}
	return netBenchIperfTCP{
		SendMbps:     roundTo(doc.End.SumSent.BitsPerSecond/1e6, 2),
		RecvMbps:     roundTo(doc.End.SumReceived.BitsPerSecond/1e6, 2),
		Retransmits:  doc.End.SumSent.Retransmits,
		HostCPUPct:   roundTo(doc.End.CPU.HostTotal, 1),
		RemoteCPUPct: roundTo(doc.End.CPU.RemoteTotal, 1),
	}, nil
}

func parseIperfUDP(raw string) (netBenchIperfUDP, error) {
	doc, err := decodeIperfJSON(raw)
	if err != nil {
		return netBenchIperfUDP{}, err
	}
	sent := doc.End.SumSent
	if sent == nil {
		sent = doc.End.Sum
	}
	recv := doc.End.SumReceived
	if recv == nil {
		recv = doc.End.Sum
	}
	if sent == nil || recv == nil {
		return netBenchIperfUDP{}, fmt.Errorf("iperf3 UDP JSON missing sum statistics")
	}
	sentSec := max(sent.Seconds, 0.001)
	recvSec := max(recv.Seconds, 0.001)
	deliveredPkts := max(sent.Packets-recv.LostPackets, 0)
	return netBenchIperfUDP{
		SendMbps:     roundTo(sent.BitsPerSecond/1e6, 2),
		RecvMbps:     roundTo(recv.BitsPerSecond/1e6, 2),
		SentPackets:  sent.Packets,
		LostPackets:  recv.LostPackets,
		LostPercent:  roundTo(recv.LostPercent, 2),
		JitterMs:     roundTo(recv.JitterMs, 3),
		PPSSent:      roundTo(float64(sent.Packets)/sentSec, 1),
		PPSRecv:      roundTo(float64(deliveredPkts)/recvSec, 1),
		HostCPUPct:   roundTo(doc.End.CPU.HostTotal, 1),
		RemoteCPUPct: roundTo(doc.End.CPU.RemoteTotal, 1),
	}, nil
}

func parseNetperfCSVLine(raw string, count int) ([]float64, error) {
	lines := strings.Split(raw, "\n")
	for i := len(lines) - 1; i >= 0; i-- {
		line := strings.TrimSpace(lines[i])
		if line == "" {
			continue
		}
		parts := strings.Split(line, ",")
		if len(parts) != count {
			continue
		}
		vals := make([]float64, count)
		ok := true
		for j, part := range parts {
			v, err := strconv.ParseFloat(strings.TrimSpace(part), 64)
			if err != nil {
				ok = false
				break
			}
			vals[j] = v
		}
		if ok {
			return vals, nil
		}
	}
	return nil, fmt.Errorf("no %d-field CSV row in netperf output: %q", count, truncateStr(raw, 240))
}

func parseNetperfRR(raw string) (netBenchNetperfRR, error) {
	vals, err := parseNetperfCSVLine(raw, 5)
	if err != nil {
		return netBenchNetperfRR{}, err
	}
	return netBenchNetperfRR{
		TPS:    roundTo(vals[0], 2),
		MeanUs: roundTo(vals[1], 2),
		P50Us:  roundTo(vals[2], 1),
		P90Us:  roundTo(vals[3], 1),
		P99Us:  roundTo(vals[4], 1),
	}, nil
}

func parseNetperfCRR(raw string) (netBenchNetperfCRR, error) {
	vals, err := parseNetperfCSVLine(raw, 3)
	if err != nil {
		return netBenchNetperfCRR{}, err
	}
	return netBenchNetperfCRR{
		TPS:    roundTo(vals[0], 2),
		MeanUs: roundTo(vals[1], 2),
		P99Us:  roundTo(vals[2], 1),
	}, nil
}

func parseProcTicks(raw string) map[int]procTick {
	out := make(map[int]procTick)
	for line := range strings.SplitSeq(raw, "\n") {
		parts := strings.SplitN(strings.TrimSpace(line), "|", 3)
		if len(parts) != 3 {
			continue
		}
		pid, err := strconv.Atoi(parts[0])
		if err != nil {
			continue
		}
		stat := parts[2]
		rp := strings.LastIndexByte(stat, ')')
		if rp < 0 || rp+2 >= len(stat) {
			continue
		}
		fields := strings.Fields(stat[rp+2:])
		if len(fields) < 13 {
			continue
		}
		utime, err1 := strconv.ParseInt(fields[11], 10, 64)
		stime, err2 := strconv.ParseInt(fields[12], 10, 64)
		if err1 != nil || err2 != nil {
			continue
		}
		out[pid] = procTick{comm: parts[1], utime: utime, stime: stime}
	}
	return out
}

// diffProcCPU converts Linux USER_HZ (100 ticks/s) deltas over wallSeconds into per-process CPU%.
func diffProcCPU(before, after map[int]procTick, wallSeconds float64) []netBenchProcCPU {
	if wallSeconds <= 0 {
		return nil
	}
	var rows []netBenchProcCPU
	for pid, cur := range after {
		prev := before[pid]
		du := max(cur.utime-prev.utime, 0)
		ds := max(cur.stime-prev.stime, 0)
		tot := du + ds
		if tot < 2 {
			continue
		}
		rows = append(rows, netBenchProcCPU{
			PID:      pid,
			Comm:     cur.comm,
			UserPct:  roundTo(float64(du)/wallSeconds, 1),
			SysPct:   roundTo(float64(ds)/wallSeconds, 1),
			TotalPct: roundTo(float64(tot)/wallSeconds, 1),
		})
	}
	slices.SortFunc(rows, func(a, b netBenchProcCPU) int {
		if a.TotalPct > b.TotalPct {
			return -1
		}
		if a.TotalPct < b.TotalPct {
			return 1
		}
		return a.PID - b.PID
	})
	return rows
}

func aggregatePathRounds(rounds []netBenchPathResult) netBenchPathResult {
	if len(rounds) == 0 {
		return netBenchPathResult{}
	}
	if len(rounds) == 1 {
		return rounds[0]
	}
	return netBenchPathResult{
		TCP1STX:   medianTCP(rounds, func(r netBenchPathResult) *netBenchIperfTCP { return r.TCP1STX }),
		TCP1SRX:   medianTCP(rounds, func(r netBenchPathResult) *netBenchIperfTCP { return r.TCP1SRX }),
		TCP4STX:   medianTCP(rounds, func(r netBenchPathResult) *netBenchIperfTCP { return r.TCP4STX }),
		UDP1400TX: medianUDP(rounds, func(r netBenchPathResult) *netBenchIperfUDP { return r.UDP1400TX }),
		UDP64TX:   medianUDP(rounds, func(r netBenchPathResult) *netBenchIperfUDP { return r.UDP64TX }),
		TCPRR:     medianRR(rounds, func(r netBenchPathResult) *netBenchNetperfRR { return r.TCPRR }),
		UDPRR:     medianRR(rounds, func(r netBenchPathResult) *netBenchNetperfRR { return r.UDPRR }),
		TCPCRR:    medianCRR(rounds, func(r netBenchPathResult) *netBenchNetperfCRR { return r.TCPCRR }),
	}
}

func medianTCP(rounds []netBenchPathResult, get func(netBenchPathResult) *netBenchIperfTCP) *netBenchIperfTCP {
	var send, recv, retx, hcpu, rcpu []float64
	for _, r := range rounds {
		v := get(r)
		if v == nil {
			continue
		}
		send, recv = append(send, v.SendMbps), append(recv, v.RecvMbps)
		retx = append(retx, float64(v.Retransmits))
		hcpu, rcpu = append(hcpu, v.HostCPUPct), append(rcpu, v.RemoteCPUPct)
	}
	if len(recv) == 0 {
		return nil
	}
	return &netBenchIperfTCP{
		SendMbps:     roundTo(median(send), 2),
		RecvMbps:     roundTo(median(recv), 2),
		Retransmits:  int(math.Round(median(retx))),
		HostCPUPct:   roundTo(median(hcpu), 1),
		RemoteCPUPct: roundTo(median(rcpu), 1),
	}
}

func medianUDP(rounds []netBenchPathResult, get func(netBenchPathResult) *netBenchIperfUDP) *netBenchIperfUDP {
	var send, recv, sp, lp, loss, jit, ppsS, ppsR, hcpu, rcpu []float64
	for _, r := range rounds {
		v := get(r)
		if v == nil {
			continue
		}
		send, recv = append(send, v.SendMbps), append(recv, v.RecvMbps)
		sp, lp = append(sp, float64(v.SentPackets)), append(lp, float64(v.LostPackets))
		loss, jit = append(loss, v.LostPercent), append(jit, v.JitterMs)
		ppsS, ppsR = append(ppsS, v.PPSSent), append(ppsR, v.PPSRecv)
		hcpu, rcpu = append(hcpu, v.HostCPUPct), append(rcpu, v.RemoteCPUPct)
	}
	if len(recv) == 0 {
		return nil
	}
	return &netBenchIperfUDP{
		SendMbps:     roundTo(median(send), 2),
		RecvMbps:     roundTo(median(recv), 2),
		SentPackets:  int(math.Round(median(sp))),
		LostPackets:  int(math.Round(median(lp))),
		LostPercent:  roundTo(median(loss), 2),
		JitterMs:     roundTo(median(jit), 3),
		PPSSent:      roundTo(median(ppsS), 1),
		PPSRecv:      roundTo(median(ppsR), 1),
		HostCPUPct:   roundTo(median(hcpu), 1),
		RemoteCPUPct: roundTo(median(rcpu), 1),
	}
}

func medianRR(rounds []netBenchPathResult, get func(netBenchPathResult) *netBenchNetperfRR) *netBenchNetperfRR {
	var tps, mean, p50, p90, p99 []float64
	for _, r := range rounds {
		v := get(r)
		if v == nil {
			continue
		}
		tps, mean = append(tps, v.TPS), append(mean, v.MeanUs)
		p50, p90, p99 = append(p50, v.P50Us), append(p90, v.P90Us), append(p99, v.P99Us)
	}
	if len(tps) == 0 {
		return nil
	}
	return &netBenchNetperfRR{
		TPS:    roundTo(median(tps), 2),
		MeanUs: roundTo(median(mean), 2),
		P50Us:  roundTo(median(p50), 1),
		P90Us:  roundTo(median(p90), 1),
		P99Us:  roundTo(median(p99), 1),
	}
}

func medianCRR(rounds []netBenchPathResult, get func(netBenchPathResult) *netBenchNetperfCRR) *netBenchNetperfCRR {
	var tps, mean, p99 []float64
	for _, r := range rounds {
		v := get(r)
		if v == nil {
			continue
		}
		tps, mean, p99 = append(tps, v.TPS), append(mean, v.MeanUs), append(p99, v.P99Us)
	}
	if len(tps) == 0 {
		return nil
	}
	return &netBenchNetperfCRR{
		TPS:    roundTo(median(tps), 2),
		MeanUs: roundTo(median(mean), 2),
		P99Us:  roundTo(median(p99), 1),
	}
}

func formatNetBenchSummary(paths []string, results map[string]netBenchPathResult, profiles map[string]netBenchCPUProfile) string {
	var b strings.Builder
	b.WriteString("| Metric |")
	for _, p := range paths {
		fmt.Fprintf(&b, " %s |", p)
	}
	b.WriteString("\n|---|")
	for range paths {
		b.WriteString("---:|")
	}
	b.WriteString("\n")
	writeRow := func(label string, cell func(netBenchPathResult) string) {
		fmt.Fprintf(&b, "| %s |", label)
		for _, p := range paths {
			fmt.Fprintf(&b, " %s |", cell(results[p]))
		}
		b.WriteString("\n")
	}
	writeRow("TCP 1s TX (Mbps)", func(r netBenchPathResult) string {
		if r.TCP1STX == nil {
			return "—"
		}
		return fmt.Sprintf("%.1f (%d retx)", r.TCP1STX.RecvMbps, r.TCP1STX.Retransmits)
	})
	writeRow("TCP 1s RX (Mbps)", func(r netBenchPathResult) string {
		if r.TCP1SRX == nil {
			return "—"
		}
		return fmt.Sprintf("%.1f (%d retx)", r.TCP1SRX.RecvMbps, r.TCP1SRX.Retransmits)
	})
	writeRow("TCP 4s TX (Mbps)", func(r netBenchPathResult) string {
		if r.TCP4STX == nil {
			return "—"
		}
		return fmt.Sprintf("%.1f (%d retx)", r.TCP4STX.RecvMbps, r.TCP4STX.Retransmits)
	})
	writeRow("UDP 1400B RX", func(r netBenchPathResult) string {
		if r.UDP1400TX == nil {
			return "—"
		}
		return fmt.Sprintf("%.1f Mbps / %.1fk PPS (%.1f%% loss)", r.UDP1400TX.RecvMbps, r.UDP1400TX.PPSRecv/1e3, r.UDP1400TX.LostPercent)
	})
	writeRow("UDP 64B RX", func(r netBenchPathResult) string {
		if r.UDP64TX == nil {
			return "—"
		}
		return fmt.Sprintf("%.1fk PPS (%.1f%% loss)", r.UDP64TX.PPSRecv/1e3, r.UDP64TX.LostPercent)
	})
	writeRow("TCP_RR (TPS / mean / P99)", func(r netBenchPathResult) string {
		if r.TCPRR == nil {
			return "—"
		}
		return fmt.Sprintf("%.0f / %.1f us / %.0f us", r.TCPRR.TPS, r.TCPRR.MeanUs, r.TCPRR.P99Us)
	})
	writeRow("UDP_RR (TPS / mean / P99)", func(r netBenchPathResult) string {
		if r.UDPRR == nil {
			return "—"
		}
		return fmt.Sprintf("%.0f / %.1f us / %.0f us", r.UDPRR.TPS, r.UDPRR.MeanUs, r.UDPRR.P99Us)
	})
	writeRow("TCP_CRR (TPS / mean)", func(r netBenchPathResult) string {
		if r.TCPCRR == nil {
			return "—"
		}
		return fmt.Sprintf("%.0f / %.1f us", r.TCPCRR.TPS, r.TCPCRR.MeanUs)
	})

	if len(profiles) > 0 {
		writeCPUProfileSummary(&b, profiles)
	}
	return strings.TrimRight(b.String(), "\n")
}

func writeCPUProfileSummary(b *strings.Builder, profiles map[string]netBenchCPUProfile) {
	b.WriteString("\n### Per-process CPU Breakdown (TCP 1s TX)\n\n")
	for _, name := range sortedMapKeys(profiles) {
		prof := profiles[name]
		fmt.Fprintf(b, "- **%s** (%.1f Mbps, %.2fs):\n", name, prof.RecvMbps, prof.WallSec)
		for i, proc := range prof.Procs {
			if i >= 6 {
				break
			}
			fmt.Fprintf(b, "  - `pid=%d %s`: total=%.1f%% (user=%.1f%%, sys=%.1f%%)\n",
				proc.PID, proc.Comm, proc.TotalPct, proc.UserPct, proc.SysPct)
		}
	}
}
