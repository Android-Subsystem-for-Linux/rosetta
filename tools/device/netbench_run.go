package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"
)

const (
	netbenchImageRepo   = "rosetta-netbench"
	netbenchImageTag    = "latest"
	netbenchImageRef    = netbenchImageRepo + ":" + netbenchImageTag
	netbenchDigestLabel = "dev.asl.netbench.digest"

	targetNetBenchBins = "//tests/bench/net:bins"
	targetNetBenchLibs = "//tests/bench/net:libs"
)

type netbenchRunner struct {
	t           *tool
	d           *device
	docker      *dockerTunnel
	bins        map[string]string
	libs        map[string]string
	paths       []string
	duration    int
	crrDuration int
	rounds      int
	cpuProfile  bool
	hostLocalIP string
	appUID      string
}

// runNetBench stages pinned prebuilt ARM64 iperf3 + netperf binaries on both Android native
// and a minimal Rosetta container image, and benchmarks native, loopback, sandbox, bridge,
// container-to-container, and published-port paths.
func runNetBench(t *tool, arguments []string) error {
	set := t.flags("[-paths all|LIST] [-duration 5] [-crr-duration 3] [-rounds 1] [-cpu-profile=true]")
	pathsFlag := set.String("paths", "all", "comma-separated paths: all or subset of "+strings.Join(netBenchAllPaths, ","))
	duration := set.Int("duration", 5, "per-test duration in seconds")
	crrDuration := set.Int("crr-duration", 3, "TCP_CRR duration in seconds")
	rounds := set.Int("rounds", 1, "number of rounds (median reported)")
	cpuProfile := set.Bool("cpu-profile", true, "capture per-process user/sys CPU% during TCP TX")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	paths, err := parseNetBenchPaths(*pathsFlag)
	if err != nil {
		return err
	}
	if *duration < 1 || *crrDuration < 1 || *rounds < 1 {
		return fmt.Errorf("-duration, -crr-duration, and -rounds must be >= 1")
	}
	r := &netbenchRunner{
		t: t, paths: paths, duration: *duration, crrDuration: *crrDuration,
		rounds: *rounds, cpuProfile: *cpuProfile,
	}
	return r.execute()
}

func (r *netbenchRunner) execute() error {
	if err := r.buildArtifacts(); err != nil {
		return err
	}
	var err error
	if r.d, err = r.t.open(); err != nil {
		return err
	}
	defer func() {
		r.stopHostServers()
		r.d.close()
	}()
	if err := r.prepareDevice(); err != nil {
		return err
	}
	if r.needsDocker() {
		if r.docker, err = startDockerTunnel(r.t.cli(), r.t.serial); err != nil {
			return err
		}
		defer r.docker.close()
		if err := r.importImage(); err != nil {
			return err
		}
	}

	roundsByPath := make(map[string][]netBenchPathResult, len(r.paths))
	for round := range r.rounds {
		for _, p := range r.paths {
			res, err := r.runPath(p, round)
			if err != nil {
				return fmt.Errorf("netbench %s round %d: %w", p, round, err)
			}
			roundsByPath[p] = append(roundsByPath[p], res)
		}
	}
	medians := make(map[string]netBenchPathResult, len(r.paths))
	for _, p := range r.paths {
		medians[p] = aggregatePathRounds(roundsByPath[p])
	}

	var profiles map[string]netBenchCPUProfile
	if r.cpuProfile && r.docker != nil {
		if profiles, err = r.collectCPUProfiles(); err != nil {
			return fmt.Errorf("netbench cpu profiles: %w", err)
		}
	}

	report := netBenchReport{
		Paths: r.paths, Rounds: roundsByPath, Median: medians, Profiles: profiles,
	}
	if err := writeJSON(filepath.Join(r.t.report, "results.json"), report); err != nil {
		return err
	}
	summary := formatNetBenchSummary(r.paths, medians, profiles)
	fmt.Println(summary)
	return os.WriteFile(filepath.Join(r.t.report, "summary.md"), []byte(summary+"\n"), 0o644)
}

func (r *netbenchRunner) needsDocker() bool {
	for _, p := range r.paths {
		if p != "native_lo" {
			return true
		}
	}
	return false
}

func (r *netbenchRunner) buildArtifacts() error {
	outputs, _, err := r.t.bazelBuildOutputs("", targetNetBenchBins, targetNetBenchLibs)
	if err != nil {
		return fmt.Errorf("build netbench Bazel targets: %w", err)
	}
	r.bins = make(map[string]string)
	for _, p := range outputs[targetNetBenchBins] {
		r.bins[filepath.Base(p)] = p
	}
	for _, req := range []string{"iperf3", "netperf", "netserver"} {
		if r.bins[req] == "" {
			return fmt.Errorf("%s missing expected binary %s", targetNetBenchBins, req)
		}
	}
	r.libs = make(map[string]string)
	for _, p := range outputs[targetNetBenchLibs] {
		r.libs[filepath.Base(p)] = p
	}
	return nil
}

func (r *netbenchRunner) prepareDevice() error {
	r.d.EnsureScreenAwake()
	if err := r.d.startMainActivity(); err != nil {
		return err
	}
	if _, err := r.d.Shell("mkdir", "-p", r.d.path("bin"), r.d.path("lib")); err != nil {
		return err
	}
	libcPath, _, err := resolveGlibcAndBusybox()
	if err != nil {
		return err
	}
	if err := r.pushNativeRuntime(filepath.Dir(libcPath)); err != nil {
		return err
	}
	if err := r.detectHostNetworkInfo(); err != nil {
		return err
	}
	meta, _ := r.t.collectDeviceMeta(r.d, appPackage, false)
	identity := meta.gfxIdentity()
	identity["paths"] = r.paths
	identity["duration_s"] = r.duration
	identity["crr_duration_s"] = r.crrDuration
	identity["rounds"] = r.rounds
	identity["host_local_ip"] = r.hostLocalIP
	identity["mask"] = r.t.mask
	return writeJSON(filepath.Join(r.t.report, "identity.json"), identity)
}

func (r *netbenchRunner) pushNativeRuntime(glibcDir string) error {
	entries, err := os.ReadDir(glibcDir)
	if err != nil {
		return fmt.Errorf("read guest glibc dir %s: %w", glibcDir, err)
	}
	for _, e := range entries {
		if e.IsDir() || !strings.Contains(e.Name(), ".so") {
			continue
		}
		if err := r.d.push(filepath.Join(glibcDir, e.Name()), "lib/"+e.Name()); err != nil {
			return err
		}
	}
	for _, name := range sortedMapKeys(r.libs) {
		if err := r.d.push(r.libs[name], "lib/"+name); err != nil {
			return err
		}
	}
	for _, name := range sortedMapKeys(r.bins) {
		if err := r.d.push(r.bins[name], "bin/"+name+".bin"); err != nil {
			return err
		}
		wrapper := fmt.Sprintf("#!/system/bin/sh\nexec %s/lib/ld-linux-aarch64.so.1 --library-path %s/lib %s/bin/%s.bin \"$@\"\n",
			r.d.dir, r.d.dir, r.d.dir, name)
		cmd := fmt.Sprintf("cat <<'EOF' > %s/bin/%s\n%sEOF\nchmod 755 %s/bin/%s", r.d.dir, name, wrapper, r.d.dir, name)
		if _, err := r.d.Shell("sh", "-c", cmd); err != nil {
			return fmt.Errorf("write native wrapper %s: %w", name, err)
		}
	}
	return nil
}

func (r *netbenchRunner) detectHostNetworkInfo() error {
	ip, err := r.d.Shell("sh", "-c",
		"ip -4 addr show scope global | awk '/inet /{print $2; exit}' | cut -d/ -f1")
	if err == nil {
		r.hostLocalIP = strings.TrimSpace(ip)
	}
	uidOut, err := r.d.Shell("sh", "-c", "dumpsys package "+appPackage+" | awk -F= '/(userId|appId)=/{gsub(/[^0-9]/, \"\", $2); if ($2 != \"\") { print $2; exit }}'")
	if err == nil && strings.TrimSpace(uidOut) != "" {
		r.appUID = strings.TrimSpace(uidOut)
	}
	needsHostIP := slices.Contains(r.paths, "sandbox_to_host") || slices.Contains(r.paths, "bridge_to_host")
	if needsHostIP && r.hostLocalIP == "" {
		return fmt.Errorf("no global IPv4 interface on device (required for sandbox_to_host/bridge_to_host)")
	}
	return nil
}

func (r *netbenchRunner) imageContentDigest(libcPath, busyboxPath string) (string, error) {
	sum := sha256.New()
	writePart := func(label, p string) error {
		d, err := fileDigest(p)
		if err != nil {
			return err
		}
		_, _ = fmt.Fprintf(sum, "%s=%s\n", label, d) // sha256.Hash.Write never fails.
		return nil
	}
	if err := writePart("libc", libcPath); err != nil {
		return "", err
	}
	if err := writePart("busybox", busyboxPath); err != nil {
		return "", err
	}
	for _, k := range sortedMapKeys(r.bins) {
		if err := writePart("bin/"+k, r.bins[k]); err != nil {
			return "", err
		}
	}
	for _, k := range sortedMapKeys(r.libs) {
		if err := writePart("lib/"+k, r.libs[k]); err != nil {
			return "", err
		}
	}
	return hex.EncodeToString(sum.Sum(nil))[:24], nil
}

func (r *netbenchRunner) importImage() error {
	libcPath, busyboxPath, err := resolveGlibcAndBusybox()
	if err != nil {
		return err
	}
	digest, err := r.imageContentDigest(libcPath, busyboxPath)
	if err != nil {
		return err
	}
	if existing, ok, err := r.docker.imageLabel(netbenchImageRef, netbenchDigestLabel); err == nil && ok && existing == digest {
		fmt.Fprintf(os.Stderr, "netbench: reusing cached image %s (digest=%s)\n", netbenchImageRef, digest)
		return nil
	}
	tmp, err := os.CreateTemp("", "rosetta-netbench-*.tar")
	if err != nil {
		return fmt.Errorf("create temp image tar: %w", err)
	}
	tmpPath := tmp.Name()
	_ = tmp.Close()
	defer func() { _ = os.Remove(tmpPath) }()
	if err := writeTarFile(tmpPath, 0, 0, r.buildImageTar); err != nil {
		return err
	}
	fmt.Fprintf(os.Stderr, "netbench: importing container image %s (digest=%s)...\n", netbenchImageRef, digest)
	return r.docker.importImageFile(netbenchImageRepo, netbenchImageTag, tmpPath,
		map[string]string{netbenchDigestLabel: digest}, 5*time.Minute)
}

func (r *netbenchRunner) buildImageTar(b *tarBuilder) error {
	if err := b.addGlibcAndBusybox(nil, []string{"sh", "sleep", "kill", "cat", "rm"}); err != nil {
		return err
	}
	for _, name := range sortedMapKeys(r.libs) {
		if err := b.copyFile("lib/"+name, r.libs[name]); err != nil {
			return err
		}
		if err := b.symlink("lib/aarch64-linux-gnu/"+name, "../"+name); err != nil {
			return err
		}
	}
	for _, name := range sortedMapKeys(r.bins) {
		if err := b.copyFile("bin/"+name, r.bins[name]); err != nil {
			return err
		}
	}
	return nil
}

func (r *netbenchRunner) startHostServers(bindIP string, iperfPort, netperfPort int) error {
	r.stopHostServers()
	pidFile := r.d.path("srv.pids")
	script := fmt.Sprintf(
		"rm -f %s; %s/bin/iperf3 -s -B %s -p %d >/dev/null 2>&1 </dev/null & echo $! >> %s; "+
			"%s/bin/netserver -L %s -p %d -D >/dev/null 2>&1 </dev/null & echo $! >> %s",
		pidFile, r.d.dir, bindIP, iperfPort, pidFile,
		r.d.dir, bindIP, netperfPort, pidFile,
	)
	if _, err := r.d.Shell("sh", "-c", script); err != nil {
		return fmt.Errorf("start host servers on %s: %w", bindIP, err)
	}
	time.Sleep(600 * time.Millisecond)
	return nil
}

func (r *netbenchRunner) stopHostServers() {
	if r.d == nil || r.d.dir == "" {
		return
	}
	pidFile := r.d.path("srv.pids")
	script := fmt.Sprintf("if [ -f %s ]; then for p in $(cat %s); do kill $p 2>/dev/null || true; done; rm -f %s; fi",
		pidFile, pidFile, pidFile)
	_, _ = r.d.Shell("sh", "-c", script)
	time.Sleep(200 * time.Millisecond)
}

type netbenchExecFn func(argv []string, timeout time.Duration) (stdout, stderr string, err error)

func (r *netbenchRunner) nativeExec() netbenchExecFn {
	return func(argv []string, _ time.Duration) (string, string, error) {
		full := append([]string{r.d.path("bin/" + argv[0])}, argv[1:]...)
		var outBuf, errBuf bytes.Buffer
		code, err := r.d.Run(r.t.taskset(full), &outBuf, &errBuf)
		if err != nil {
			return outBuf.String(), errBuf.String(), err
		}
		if code != 0 {
			return outBuf.String(), errBuf.String(), fmt.Errorf("exit %d: %s", code, truncateStr(errBuf.String(), 200))
		}
		return outBuf.String(), errBuf.String(), nil
	}
}

func (r *netbenchRunner) containerExec(cid string) netbenchExecFn {
	return func(argv []string, timeout time.Duration) (string, string, error) {
		return r.docker.execContainer(cid, argv, timeout)
	}
}

func (r *netbenchRunner) startSleepContainer(networkMode string, portBindings map[string]any) (string, error) {
	hostCfg := map[string]any{}
	if networkMode != "" {
		hostCfg["NetworkMode"] = networkMode
	}
	body := map[string]any{
		"Image": netbenchImageRef, "Cmd": []string{"/bin/sleep", "600"},
		"Tty": false, "HostConfig": hostCfg,
	}
	if len(portBindings) > 0 {
		exposed := make(map[string]struct{}, len(portBindings))
		for spec := range portBindings {
			exposed[spec] = struct{}{}
		}
		body["ExposedPorts"] = exposed
		hostCfg["PortBindings"] = portBindings
	}
	cid, err := r.docker.createContainerWithConfig(body)
	if err != nil {
		return "", err
	}
	if err := r.docker.startContainer(cid); err != nil {
		r.docker.removeContainer(cid)
		return "", err
	}
	return cid, nil
}
