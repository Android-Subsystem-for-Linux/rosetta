package main

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"
)

func (r *netbenchRunner) runPath(pathName string, round int) (netBenchPathResult, error) {
	fmt.Fprintf(os.Stderr, "\n=== netbench [%s] round %d ===\n", pathName, round)
	switch pathName {
	case "native_lo":
		if err := r.startHostServers("127.0.0.1", 15201, 12865); err != nil {
			return netBenchPathResult{}, err
		}
		defer r.stopHostServers()
		return r.runFullSuite(pathName, round, r.nativeExec(), "127.0.0.1", 15201, 12865)

	case "guest_lo":
		cid, err := r.startSleepContainer("host", nil)
		if err != nil {
			return netBenchPathResult{}, err
		}
		defer r.docker.removeContainer(cid)
		if err := r.startContainerServers(cid, "127.0.0.1", 15211, 12871); err != nil {
			return netBenchPathResult{}, err
		}
		return r.runFullSuite(pathName, round, r.containerExec(cid), "127.0.0.1", 15211, 12871)

	case "sandbox_to_host":
		if err := r.startHostServers(r.hostLocalIP, 15202, 12866); err != nil {
			return netBenchPathResult{}, err
		}
		defer r.stopHostServers()
		cid, err := r.startSleepContainer("host", nil)
		if err != nil {
			return netBenchPathResult{}, err
		}
		defer r.docker.removeContainer(cid)
		return r.runFullSuite(pathName, round, r.containerExec(cid), r.hostLocalIP, 15202, 12866)

	case "bridge_to_host":
		if err := r.startHostServers(r.hostLocalIP, 15202, 12866); err != nil {
			return netBenchPathResult{}, err
		}
		defer r.stopHostServers()
		cid, err := r.startSleepContainer("bridge", nil)
		if err != nil {
			return netBenchPathResult{}, err
		}
		defer r.docker.removeContainer(cid)
		return r.runFullSuite(pathName, round, r.containerExec(cid), r.hostLocalIP, 15202, 12866)

	case "bridge_c2c":
		return r.runBridgeC2CSuite(round)

	case "host_to_bridge_pub":
		return r.runPublishedPortSuite(round)

	default:
		return netBenchPathResult{}, fmt.Errorf("unknown path %q", pathName)
	}
}

func (r *netbenchRunner) runBridgeC2CSuite(round int) (netBenchPathResult, error) {
	srvCID, err := r.startSleepContainer("bridge", nil)
	if err != nil {
		return netBenchPathResult{}, err
	}
	defer r.docker.removeContainer(srvCID)
	srvIP, err := r.docker.containerIP(srvCID)
	if err != nil {
		return netBenchPathResult{}, err
	}
	if err := r.startContainerServers(srvCID, "", 15221, 12881); err != nil {
		return netBenchPathResult{}, err
	}
	cliCID, err := r.startSleepContainer("bridge", nil)
	if err != nil {
		return netBenchPathResult{}, err
	}
	defer r.docker.removeContainer(cliCID)
	return r.runFullSuite("bridge_c2c", round, r.containerExec(cliCID), srvIP, 15221, 12881)
}

func (r *netbenchRunner) startContainerServers(cid, bindIP string, iperfPort, netperfPort int) error {
	iperfCmd := []string{"/bin/iperf3", "-s", "-p", fmt.Sprintf("%d", iperfPort)}
	netperfCmd := []string{"/bin/netserver", "-p", fmt.Sprintf("%d", netperfPort), "-D"}
	if bindIP != "" {
		iperfCmd = append(iperfCmd, "-B", bindIP)
		netperfCmd = append(netperfCmd, "-L", bindIP)
	}
	if err := r.docker.execContainerDetached(cid, iperfCmd); err != nil {
		return fmt.Errorf("start container iperf3 server: %w", err)
	}
	if err := r.docker.execContainerDetached(cid, netperfCmd); err != nil {
		return fmt.Errorf("start container netserver: %w", err)
	}
	time.Sleep(1200 * time.Millisecond)
	return nil
}

func (r *netbenchRunner) runPublishedPortSuite(round int) (netBenchPathResult, error) {
	bindings := map[string]any{
		"15231/tcp": []map[string]string{{"HostIp": "127.0.0.1", "HostPort": "15231"}},
		"15231/udp": []map[string]string{{"HostIp": "127.0.0.1", "HostPort": "15231"}},
	}
	cid, err := r.startSleepContainer("bridge", bindings)
	if err != nil {
		return netBenchPathResult{}, err
	}
	defer r.docker.removeContainer(cid)
	if err := r.docker.execContainerDetached(cid, []string{"/bin/iperf3", "-s", "-p", "15231"}); err != nil {
		return netBenchPathResult{}, err
	}
	time.Sleep(1500 * time.Millisecond)

	var res netBenchPathResult
	execFn := r.nativeExec()
	dur := fmt.Sprintf("%d", r.duration)
	if v, err := r.measureTCP("host_to_bridge_pub", round, "tcp_1s_tx", execFn,
		[]string{"iperf3", "-c", "127.0.0.1", "-p", "15231", "-t", dur, "-J"}); err != nil {
		return res, err
	} else {
		res.TCP1STX = &v
	}
	if v, err := r.measureTCP("host_to_bridge_pub", round, "tcp_1s_rx", execFn,
		[]string{"iperf3", "-c", "127.0.0.1", "-p", "15231", "-t", dur, "-R", "-J"}); err != nil {
		return res, err
	} else {
		res.TCP1SRX = &v
	}
	if v, err := r.measureUDP("host_to_bridge_pub", round, "udp_1400_tx", execFn,
		[]string{"iperf3", "-c", "127.0.0.1", "-p", "15231", "-u", "-b", "0", "-l", "1400", "-t", dur, "-J"}); err != nil {
		return res, err
	} else {
		res.UDP1400TX = &v
	}
	return res, nil
}

func (r *netbenchRunner) runFullSuite(pathName string, round int, execFn netbenchExecFn, serverIP string, iperfPort, netperfPort int) (netBenchPathResult, error) {
	var res netBenchPathResult
	dur, crrDur := fmt.Sprintf("%d", r.duration), fmt.Sprintf("%d", r.crrDuration)
	ipPort, npPort := fmt.Sprintf("%d", iperfPort), fmt.Sprintf("%d", netperfPort)

	if v, err := r.measureTCP(pathName, round, "tcp_1s_tx", execFn,
		[]string{"iperf3", "-c", serverIP, "-p", ipPort, "-t", dur, "-J"}); err != nil {
		return res, err
	} else {
		res.TCP1STX = &v
	}
	if v, err := r.measureTCP(pathName, round, "tcp_1s_rx", execFn,
		[]string{"iperf3", "-c", serverIP, "-p", ipPort, "-t", dur, "-R", "-J"}); err != nil {
		return res, err
	} else {
		res.TCP1SRX = &v
	}
	if v, err := r.measureTCP(pathName, round, "tcp_4s_tx", execFn,
		[]string{"iperf3", "-c", serverIP, "-p", ipPort, "-t", dur, "-P", "4", "-J"}); err != nil {
		return res, err
	} else {
		res.TCP4STX = &v
	}
	if v, err := r.measureUDP(pathName, round, "udp_1400_tx", execFn,
		[]string{"iperf3", "-c", serverIP, "-p", ipPort, "-u", "-b", "0", "-l", "1400", "-t", dur, "-J"}); err != nil {
		return res, err
	} else {
		res.UDP1400TX = &v
	}
	if v, err := r.measureUDP(pathName, round, "udp_64_tx", execFn,
		[]string{"iperf3", "-c", serverIP, "-p", ipPort, "-u", "-b", "0", "-l", "64", "-t", dur, "-J"}); err != nil {
		return res, err
	} else {
		res.UDP64TX = &v
	}
	if v, err := r.measureRR(pathName, round, "tcp_rr", execFn,
		[]string{"netperf", "-H", serverIP, "-p", npPort, "-t", "TCP_RR", "-l", dur, "--", "-o", "throughput,mean_latency,p50_latency,p90_latency,p99_latency"}); err != nil {
		return res, err
	} else {
		res.TCPRR = &v
	}
	if v, err := r.measureRR(pathName, round, "udp_rr", execFn,
		[]string{"netperf", "-H", serverIP, "-p", npPort, "-t", "UDP_RR", "-l", dur, "--", "-o", "throughput,mean_latency,p50_latency,p90_latency,p99_latency"}); err != nil {
		return res, err
	} else {
		res.UDPRR = &v
	}
	if v, err := r.measureCRR(pathName, round, "tcp_crr", execFn,
		[]string{"netperf", "-H", serverIP, "-p", npPort, "-t", "TCP_CRR", "-l", crrDur, "--", "-o", "throughput,mean_latency,p99_latency"}); err != nil {
		return res, err
	} else {
		res.TCPCRR = &v
	}
	return res, nil
}

func (r *netbenchRunner) runLogged(pathName string, round int, key string, execFn netbenchExecFn, argv []string) (string, error) {
	timeout := time.Duration(max(r.duration*6, 45)) * time.Second
	stdout, stderr, err := execFn(argv, timeout)
	logPath := filepath.Join(r.t.report, fmt.Sprintf("%s-r%d-%s.log", pathName, round, key))
	content := "$ " + strings.Join(argv, " ") + "\n--- stdout ---\n" + stdout
	if strings.TrimSpace(stderr) != "" {
		content += "\n--- stderr ---\n" + stderr
	}
	_ = os.WriteFile(logPath, []byte(content), 0o644)
	if err != nil {
		return stdout, fmt.Errorf("%s: %w", key, err)
	}
	return stdout, nil
}

func (r *netbenchRunner) measureTCP(pathName string, round int, key string, execFn netbenchExecFn, argv []string) (netBenchIperfTCP, error) {
	out, err := r.runLogged(pathName, round, key, execFn, argv)
	if err != nil {
		return netBenchIperfTCP{}, err
	}
	v, err := parseIperfTCP(out)
	if err == nil {
		fmt.Fprintf(os.Stderr, "  %-12s %.1f Mbps (retx=%d)\n", key, v.RecvMbps, v.Retransmits)
	}
	return v, err
}

func (r *netbenchRunner) measureUDP(pathName string, round int, key string, execFn netbenchExecFn, argv []string) (netBenchIperfUDP, error) {
	out, err := r.runLogged(pathName, round, key, execFn, argv)
	if err != nil {
		return netBenchIperfUDP{}, err
	}
	v, err := parseIperfUDP(out)
	if err == nil {
		fmt.Fprintf(os.Stderr, "  %-12s %.1f Mbps / %.1fk PPS (loss=%.1f%%)\n", key, v.RecvMbps, v.PPSRecv/1e3, v.LostPercent)
	}
	return v, err
}

func (r *netbenchRunner) measureRR(pathName string, round int, key string, execFn netbenchExecFn, argv []string) (netBenchNetperfRR, error) {
	out, err := r.runLogged(pathName, round, key, execFn, argv)
	if err != nil {
		return netBenchNetperfRR{}, err
	}
	v, err := parseNetperfRR(out)
	if err == nil {
		fmt.Fprintf(os.Stderr, "  %-12s %.0f TPS (mean=%.1fus, p99=%.0fus)\n", key, v.TPS, v.MeanUs, v.P99Us)
	}
	return v, err
}

func (r *netbenchRunner) measureCRR(pathName string, round int, key string, execFn netbenchExecFn, argv []string) (netBenchNetperfCRR, error) {
	out, err := r.runLogged(pathName, round, key, execFn, argv)
	if err != nil {
		return netBenchNetperfCRR{}, err
	}
	v, err := parseNetperfCRR(out)
	if err == nil {
		fmt.Fprintf(os.Stderr, "  %-12s %.0f TPS (mean=%.1fus)\n", key, v.TPS, v.MeanUs)
	}
	return v, err
}

func (r *netbenchRunner) sampleAppTicks() (map[int]procTick, error) {
	if r.appUID == "" {
		return nil, fmt.Errorf("cannot sample app CPU ticks: failed to resolve UID for %s", appPackage)
	}
	script := fmt.Sprintf(
		"for pid in $(ps -u %s -o PID= 2>/dev/null; cat %s 2>/dev/null); do "+
			"  [ -r /proc/$pid/stat ] && echo \"$pid|$(cat /proc/$pid/comm)|$(cat /proc/$pid/stat)\"; "+
			"done; true",
		r.appUID, r.d.path("srv.pids"),
	)
	out, err := r.d.Shell("sh", "-c", script)
	if err != nil {
		return nil, err
	}
	return parseProcTicks(out), nil
}

func (r *netbenchRunner) collectCPUProfiles() (map[string]netBenchCPUProfile, error) {
	profiles := make(map[string]netBenchCPUProfile)
	dur := fmt.Sprintf("%d", max(r.duration, 5))

	if slices.Contains(r.paths, "sandbox_to_host") || slices.Contains(r.paths, "bridge_to_host") {
		if err := r.startHostServers(r.hostLocalIP, 15202, 12866); err != nil {
			return nil, err
		}
		defer r.stopHostServers()
		for _, mode := range []struct{ path, net string }{
			{"sandbox_to_host", "host"},
			{"bridge_to_host", "bridge"},
		} {
			if !slices.Contains(r.paths, mode.path) {
				continue
			}
			prof, err := r.profileOneTCP(mode.path+"_tcp_tx", mode.net, r.hostLocalIP, 15202, dur)
			if err != nil {
				return nil, err
			}
			profiles[mode.path+"_tcp_tx"] = prof
		}
	}
	if slices.Contains(r.paths, "bridge_c2c") {
		srvCID, err := r.startSleepContainer("bridge", nil)
		if err != nil {
			return nil, err
		}
		defer r.docker.removeContainer(srvCID)
		srvIP, err := r.docker.containerIP(srvCID)
		if err != nil {
			return nil, err
		}
		if err := r.startContainerServers(srvCID, "", 15221, 12881); err != nil {
			return nil, err
		}
		prof, err := r.profileOneTCP("bridge_c2c_tcp_tx", "bridge", srvIP, 15221, dur)
		if err != nil {
			return nil, err
		}
		profiles["bridge_c2c_tcp_tx"] = prof
	}
	return profiles, nil
}

func (r *netbenchRunner) profileOneTCP(label, netMode, serverIP string, port int, dur string) (netBenchCPUProfile, error) {
	cid, err := r.startSleepContainer(netMode, nil)
	if err != nil {
		return netBenchCPUProfile{}, err
	}
	defer r.docker.removeContainer(cid)
	before, err := r.sampleAppTicks()
	if err != nil {
		return netBenchCPUProfile{}, err
	}
	t0 := time.Now()
	stdout, _, err := r.docker.execContainer(cid,
		[]string{"iperf3", "-c", serverIP, "-p", fmt.Sprintf("%d", port), "-t", dur, "-J"},
		time.Duration(max(r.duration*6, 45))*time.Second)
	wall := time.Since(t0).Seconds()
	after, tickErr := r.sampleAppTicks()
	if err != nil {
		return netBenchCPUProfile{}, fmt.Errorf("profile %s: %w", label, err)
	}
	if tickErr != nil {
		return netBenchCPUProfile{}, tickErr
	}
	tcpRes, err := parseIperfTCP(stdout)
	if err != nil {
		return netBenchCPUProfile{}, err
	}
	return netBenchCPUProfile{
		RecvMbps: tcpRes.RecvMbps,
		WallSec:  roundTo(wall, 2),
		Procs:    diffProcCPU(before, after, wall),
	}, nil
}
