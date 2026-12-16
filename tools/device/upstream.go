package main

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

const testPackage = appPackage + ".test"

var (
	// Upstream NewSpecWithArgs gives the virtual guest root specutils.AllCapabilities.
	allCapabilities = strings.Fields(`CAP_AUDIT_CONTROL CAP_AUDIT_READ CAP_AUDIT_WRITE CAP_BLOCK_SUSPEND
		CAP_BPF CAP_CHECKPOINT_RESTORE CAP_CHOWN CAP_DAC_OVERRIDE CAP_DAC_READ_SEARCH CAP_FOWNER CAP_FSETID
		CAP_IPC_LOCK CAP_IPC_OWNER CAP_KILL CAP_LEASE CAP_LINUX_IMMUTABLE CAP_MAC_ADMIN CAP_MAC_OVERRIDE
		CAP_MKNOD CAP_NET_ADMIN CAP_NET_BIND_SERVICE CAP_NET_BROADCAST CAP_NET_RAW CAP_PERFMON CAP_SETFCAP
		CAP_SETGID CAP_SETPCAP CAP_SETUID CAP_SYSLOG CAP_SYS_ADMIN CAP_SYS_BOOT CAP_SYS_CHROOT CAP_SYS_MODULE
		CAP_SYS_NICE CAP_SYS_PACCT CAP_SYS_PTRACE CAP_SYS_RAWIO CAP_SYS_RESOURCE CAP_SYS_TIME
		CAP_SYS_TTY_CONFIG CAP_WAKE_ALARM`)
	// Targets whose host fixtures run in the app's own SELinux domain, inside the test APK.
	externalTargets = map[string]bool{"host_pty_test": true, "connect_external_test": true,
		"bind_external_test": true, "pipe_external_test": true}
	extraNICTargets = map[string]bool{"socket_bind_to_device_test": true,
		"socket_bind_to_device_sequence_test": true, "socket_bind_to_device_distribution_test": true}
)

// upstreamPlan freezes the discovered GTest cases of a target and their shards; the test APK
// reads it for the targets it runs.
type upstreamPlan struct {
	Target          string         `json:"target"`
	Policy          targetPolicy   `json:"policy"`
	Discovered      []string       `json:"discovered"`
	Shards          []plannedShard `json:"shards"`
	GTestFilter     *string        `json:"gtest_filter"`
	DiscoverySHA256 string         `json:"discovery_sha256"`
	EmptyCompiled   bool           `json:"empty_compiled_target"`
}

type plannedShard struct {
	Index    int      `json:"index"`
	Selected []string `json:"selected"`
	Cases    []string `json:"cases"`
}

// upstreamRun is one baseline run on one device; its results go to t.report.
type upstreamRun struct {
	t           *tool
	d           *device
	arch        string
	bin         string
	binFiles    map[string]string
	rootfsFiles map[string]string
	auxFiles    map[string]string
	private     string // app-relative guest rootfs
	root        string
	cli         string
	id          string
	jobs        int
	filter      string
	probe       bool
	env         []string
	targets     []string
	upstream    *upstreamPolicy
	policies    map[string]targetPolicy
	epoch       time.Time
}

// runUpstream runs the original gVisor syscall tests on the device through the installed APK
// and the host runsc, with the shards and time limits of the fixed release.
func runUpstream(t *tool, arguments []string) error {
	return runUpstreamWithBins(t, arguments, nil)
}

func runUpstreamWithBins(t *tool, arguments []string, binFiles map[string]string) error {
	set := t.flags("[-arch arm64|x86_64] [-jobs 1|2] [-filter GTEST_FILTER] [-supplemental-timeout SECONDS] " +
		"[-probe -bin DIR] [TARGET]...")
	r := &upstreamRun{t: t, epoch: time.Now(), binFiles: binFiles}
	set.StringVar(&r.arch, "arch", "arm64", "guest architecture: arm64 or x86_64")
	set.IntVar(&r.jobs, "jobs", 2, "shards that run at once: 1 or 2")
	set.StringVar(&r.filter, "filter", "", "GTest filter for a diagnostic run; the result records it")
	supplemental := set.Int("supplemental-timeout", 0,
		"seconds for each binary without an upstream syscall_test declaration")
	set.BoolVar(&r.probe, "probe", false, "run standalone guest programs of -bin instead of GTest binaries")
	set.StringVar(&r.bin, "bin", "", "directory of custom guest programs (default: Bazel //tests/upstream targets)")
	probeTimeout := set.Int("probe-timeout", 300, "seconds for each standalone program")
	set.Var((*values)(&r.env), "env", "NAME=VALUE for the guest; repeatable")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	if t.serial == "" {
		return fmt.Errorf("-serial is required: runsc connects to that device")
	}
	if r.arch != "arm64" && r.arch != "x86_64" {
		return fmt.Errorf("-arch %q is not arm64 or x86_64", r.arch)
	}
	if r.jobs != 1 && r.jobs != 2 {
		return fmt.Errorf("-jobs must be 1 or 2")
	}
	r.private = "files/upstream-rootfs-" + r.arch
	r.root = "/data/user/0/" + appPackage + "/" + r.private
	r.cli = t.cli()
	r.id = strconv.FormatInt(time.Now().UnixNano(), 10)
	r.targets = set.Args()
	if err := r.prepareInputs(); err != nil {
		return err
	}
	if err := r.resolvePolicies(*supplemental, *probeTimeout); err != nil {
		return err
	}
	var err error
	if r.d, err = t.open(); err != nil {
		return err
	}
	defer r.d.close()
	failed, err := r.run()
	if err != nil {
		return err
	}
	return status(min(failed, 1))
}

func (r *upstreamRun) prepareInputs() error {
	r.rootfsFiles = map[string]string{}
	r.auxFiles = map[string]string{}
	policyTarget := "//tests/upstream:policy_json"

	switch {
	case len(r.binFiles) > 0:
		policy, err := r.t.loadUpstreamPolicy()
		if err != nil {
			return err
		}
		r.upstream = policy
		if len(r.targets) == 0 {
			for name := range r.binFiles {
				r.targets = append(r.targets, name)
			}
			sort.Strings(r.targets)
		}
		return nil

	case r.probe && r.bin == "":
		byTarget, _, err := r.t.bazelBuildOutputs("", policyTarget, "//tests/upstream:probes")
		if err != nil {
			return err
		}
		policyPath, err := firstTargetOutput(byTarget, policyTarget)
		if err != nil {
			return err
		}
		if r.upstream, err = loadUpstreamPolicyFile(policyPath); err != nil {
			return err
		}
		probes, err := targetOutputs(byTarget, "//tests/upstream:probes")
		if err != nil {
			return err
		}
		r.binFiles = make(map[string]string, len(probes))
		for _, path := range probes {
			r.binFiles[filepath.Base(path)] = path
		}
		if len(r.targets) == 0 {
			for name := range r.binFiles {
				r.targets = append(r.targets, name)
			}
			sort.Strings(r.targets)
		}
		return nil

	case r.probe:
		r.bin = r.t.path(r.bin)
		policy, err := r.t.loadUpstreamPolicy()
		if err != nil {
			return err
		}
		r.upstream = policy
		return r.discoverCustomBins()

	default:
		auxTarget := "//tests/upstream:aux_" + r.arch
		rootfsTarget := "//tests/upstream:rootfs_" + r.arch
		buildTargets := []string{policyTarget, auxTarget, rootfsTarget}
		binsTarget := "//tests/upstream:bins_" + r.arch
		switch {
		case r.bin != "":
			r.bin = r.t.path(r.bin)
		case len(r.targets) == 0:
			buildTargets = append(buildTargets, binsTarget)
		default:
			for _, name := range r.targets {
				buildTargets = append(buildTargets, "@gvisor_upstream_tests//:"+r.arch+"_"+name)
			}
		}
		byTarget, _, err := r.t.bazelBuildOutputs("", buildTargets...)
		if err != nil {
			return err
		}
		policyPath, err := firstTargetOutput(byTarget, policyTarget)
		if err != nil {
			return err
		}
		if r.upstream, err = loadUpstreamPolicyFile(policyPath); err != nil {
			return err
		}
		rootfsPaths, err := targetOutputs(byTarget, rootfsTarget)
		if err != nil {
			return err
		}
		for _, path := range rootfsPaths {
			rel, err := upstreamRootfsGuestPath(r.arch, path)
			if err != nil {
				return err
			}
			r.rootfsFiles[rel] = path
		}
		auxPaths, err := targetOutputs(byTarget, auxTarget)
		if err != nil {
			return err
		}
		for _, path := range auxPaths {
			r.auxFiles[upstreamAuxGuestPath(filepath.Base(path))] = path
		}
		switch {
		case r.bin != "":
			return r.discoverCustomBins()
		case len(r.targets) == 0:
			bins, err := targetOutputs(byTarget, binsTarget)
			if err != nil {
				return err
			}
			r.binFiles = make(map[string]string, len(bins))
			for _, path := range bins {
				name := filepath.Base(path)
				r.binFiles[name] = path
				r.targets = append(r.targets, name)
			}
			sort.Strings(r.targets)
			return nil
		default:
			r.binFiles = make(map[string]string, len(r.targets))
			for _, name := range r.targets {
				path, err := firstTargetOutput(byTarget, "@gvisor_upstream_tests//:"+r.arch+"_"+name)
				if err != nil {
					return err
				}
				r.binFiles[name] = path
			}
			return nil
		}
	}
}

func (r *upstreamRun) discoverCustomBins() error {
	if len(r.targets) > 0 {
		return nil
	}
	names, err := filepath.Glob(filepath.Join(r.bin, "*_test"))
	if err != nil || len(names) == 0 {
		return fmt.Errorf("no test binaries in %s", r.bin)
	}
	for _, name := range names {
		r.targets = append(r.targets, filepath.Base(name))
	}
	sort.Strings(r.targets)
	return nil
}

func upstreamRootfsGuestPath(arch, hostPath string) (string, error) {
	marker := "upstream_rootfs_" + arch + "/"
	slash := filepath.ToSlash(hostPath)
	_, rel, ok := strings.Cut(slash, marker)
	if !ok || rel == "" || strings.HasPrefix(rel, "/") || strings.Contains(rel, "..") {
		return "", fmt.Errorf("cannot derive guest rootfs path from %s (expected %s)", hostPath, marker)
	}
	return rel, nil
}

func upstreamAuxGuestPath(name string) string {
	switch name {
	case "test_app":
		return "_main/test/cmd/test_app/test_app"
	case "rseq":
		return "_main/test/syscalls/linux/rseq/rseq"
	default:
		return "_main/test/syscalls/linux/" + name
	}
}

func (r *upstreamRun) resolvePolicies(supplemental, probeTimeout int) error {
	r.policies = map[string]targetPolicy{}
	for _, target := range r.targets {
		policy, declared := r.upstream.targets[target]
		switch {
		case r.probe:
			policy = targetPolicy{TimeoutSeconds: probeTimeout, ShardCount: 1, OneSandbox: true, BudgetSource: "standalone-probe"}
		case !declared && supplemental <= 0:
			// A cc_binary without syscall_test has no upstream budget to reproduce.
			return fmt.Errorf("%s has no upstream syscall_test declaration; give -supplemental-timeout", target)
		case !declared:
			policy = targetPolicy{TimeoutSeconds: supplemental, ShardCount: 1, OneSandbox: true, BudgetSource: "supplemental-explicit"}
		}
		if policy.TimeoutSeconds <= 0 {
			return fmt.Errorf("%s: execution budget must be positive", target)
		}
		r.policies[target] = policy
	}
	return nil
}

// fixtureTargets are the targets the test APK runs: host fixtures and per-case Kernels.
func (r *upstreamRun) fixtureTargets() []string {
	var targets []string
	for _, target := range r.targets {
		if !r.probe && (externalTargets[target] || !r.policies[target].OneSandbox) {
			targets = append(targets, target)
		}
	}
	return targets
}

func (r *upstreamRun) run() (int, error) {
	frozen, err := r.freeze()
	if err != nil {
		return 0, err
	}
	if err := r.stage(); err != nil {
		return 0, err
	}
	plans := make([]upstreamPlan, len(r.targets))
	if err := parallel(len(r.targets), r.jobs, func(i int) (err error) {
		plans[i], err = r.prepare(r.targets[i])
		return err
	}); err != nil {
		return 0, err
	}
	byTarget := map[string]upstreamPlan{}
	for _, plan := range plans {
		byTarget[plan.Target] = plan
	}
	external := r.fixtureTargets()
	var reports []targetReport
	if len(external) > 0 {
		if reports, err = r.fixtures(external, byTarget); err != nil {
			return 0, err
		}
		// Instrumentation stops the package on exit; some ROMs then refuse the CLI's
		// background service start until the activity has been opened.
		if _, err := r.d.output("shell", "am", "start", "-W", "-n", appPackage+"/"+appPackage+".MainActivity"); err != nil {
			return 0, err
		}
	}
	var remaining []upstreamPlan
	for _, plan := range plans {
		if !slices.Contains(external, plan.Target) {
			remaining = append(remaining, plan)
		}
	}
	reports = append(reports, r.runTargets(remaining)...)
	if err := r.checkUnchanged(frozen); err != nil {
		return 0, err
	}
	return r.summarize(frozen, reports)
}

// parallel calls work for 0..count-1 on at most jobs goroutines and joins their errors.
func parallel(count, jobs int, work func(int) error) error {
	next := make(chan int)
	errs := make([]error, count)
	var group sync.WaitGroup
	for range jobs {
		group.Go(func() {
			for i := range next {
				errs[i] = work(i)
			}
		})
	}
	for i := range count {
		next <- i
	}
	close(next)
	group.Wait()
	return errors.Join(errs...)
}

// baseSpec is the OCI configuration upstream's runner gives the target, plus the fixture
// annotations and mounts some targets need.
func (r *upstreamRun) baseSpec(target string, arguments ...string) map[string]any {
	support := "32BIT:FALSE,ALIGNMENT_CHECK:FALSE,MULTIPROCESS:TRUE,INT3:FALSE,VSYSCALL:FALSE"
	if r.arch == "x86_64" {
		support = "32BIT:FALSE,ALIGNMENT_CHECK:FALSE,MULTIPROCESS:TRUE,INT3:TRUE,VSYSCALL:TRUE"
	}
	environment := append([]string{"TEST_ON_GVISOR=systrap", "GVISOR_NETWORK=none", "GVISOR_RUNTIME=runsc",
		"IOURING_ENABLED=FALSE", "GVISOR_SAVE_TEST=FALSE", "TEST_TMPDIR=/tmp", "RUNFILES_DIR=/", "TEST_SRCDIR=/",
		"TEST_WORKSPACE=_main", "GVISOR_PLATFORM_SUPPORT=" + support}, r.env...)
	capabilities := map[string][]string{}
	for _, field := range []string{"bounding", "effective", "inheritable", "permitted", "ambient"} {
		capabilities[field] = allCapabilities
	}
	// 上游 runner 以 --network=none 运行 netstack 目标。
	annotations := map[string]string{"dev.gvisor.flag.allow-suid": "true", "dev.gvisor.flag.allow-packet-socket-write": "true",
		"dev.gvisor.flag.network": "none"}
	if extraNICTargets[target] {
		annotations["dev.rosetta.network.extra-nics"] = "5"
	}
	var mounts []map[string]string
	for _, mount := range [][2]string{{"/proc", "proc"}, {"/sys", "sysfs"}, {"/tmp", "tmpfs"}, {"/dev", "devtmpfs"},
		{"/dev/pts", "devpts"}, {"/dev/shm", "tmpfs"}, {"/dev/mqueue", "mqueue"}} {
		mounts = append(mounts, map[string]string{"destination": mount[0], "type": mount[1]})
	}
	switch target {
	case "cgroup_test":
		mounts = append(mounts, map[string]string{"destination": "/sys/fs/cgroup", "type": "cgroup"})
	case "cgroup2_test":
		mounts = append(mounts, map[string]string{"destination": "/sys/fs/cgroup", "type": "cgroup2"})
	}
	return map[string]any{
		"ociVersion": "1.0.2", "hostname": "rosetta", "root": map[string]string{"path": r.root},
		"process": map[string]any{"args": append([]string{"/bin/" + target}, arguments...), "env": environment,
			"cwd": "/", "capabilities": capabilities},
		"annotations": annotations, "mounts": mounts,
	}
}

// freeze records the inputs and environment the results belong to; a run directory is never
// reused.
func (r *upstreamRun) freeze() (map[string]any, error) {
	path := filepath.Join(r.t.report, "freeze.json")
	if _, err := os.Stat(path); err == nil {
		return nil, fmt.Errorf("%s exists: frozen runs are not overwritten; use a new -report", path)
	}
	shell := func(argv ...string) string {
		out, _ := r.d.shell(argv...)
		return out
	}
	if !regexp.MustCompile(`(?m)^KernelPageSize:\s+4 kB$`).MatchString(shell("cat", "/proc/self/smaps")) {
		return nil, fmt.Errorf("the baseline requires a device with 4 KiB pages")
	}
	online := shell("cat", "/sys/devices/system/cpu/online")
	cpus := 0
	for _, span := range strings.Split(online, ",") {
		first, last, _ := strings.Cut(span, "-")
		low, _ := strconv.Atoi(first)
		high, err := strconv.Atoi(last)
		if err != nil {
			high = low
		}
		cpus += high - low + 1
	}
	elf := map[string]string{}
	for _, target := range r.targets {
		sum, err := fileDigest(r.targetPath(target))
		if err != nil {
			return nil, err
		}
		elf[target] = sum
	}
	inputs := map[string]string{}
	for _, collection := range []map[string]string{r.rootfsFiles, r.auxFiles} {
		for guestPath, hostPath := range collection {
			sum, err := fileDigest(hostPath)
			if err != nil {
				return nil, err
			}
			inputs[guestPath] = sum
		}
	}
	cli, err := fileDigest(r.cli)
	if err != nil {
		return nil, fmt.Errorf("cli: %w; build it with bazel build //devtools/cli:devtools", err)
	}
	apk, err := r.d.installed(appPackage)
	if err != nil {
		return nil, err
	}
	dexopt, err := r.dexopt()
	if err != nil {
		return nil, err
	}
	source, _ := exec.Command("git", "-C", r.t.root, "rev-parse", "HEAD").Output()
	diff, _ := exec.Command("git", "-C", r.t.root, "diff", "--submodule=diff").Output()
	diffSum := sha256.Sum256(diff)
	var filter any
	if r.filter != "" {
		filter = r.filter
	}
	kind := "upstream"
	if r.probe {
		kind = "probe"
	}
	record := map[string]any{"device": r.t.serial, "arch": r.arch, "execution_policy": r.upstream.freeze(),
		"target_policy": r.policies, "jobs": r.jobs, "gtest_filter": filter, "targets": r.targets, "kind": kind,
		"apk": apk, "dexopt": dexopt, "cli": cli, "elf": elf,
		"rootfs_inputs": inputs, "api": shell("getprop", "ro.build.version.sdk"), "kernel": shell("uname", "-a"),
		"cpus": cpus, "cpu_online": online, "page_size": 4096, "source": strings.TrimSpace(string(source)),
		"source_diff": hex.EncodeToString(diffSum[:])}
	if len(r.fixtureTargets()) > 0 {
		if record["test_apk"], err = r.d.installed(testPackage); err != nil {
			return nil, err
		}
	}
	return record, writeJSON(path, record)
}

// Some ROMs omit dexopt from the package dump. The installed odex header records
// the filter dex2oat actually used, including for debuggable APKs.
func (r *upstreamRun) dexopt() (string, error) {
	dump, err := r.d.output("shell", "dumpsys", "package", appPackage)
	if err != nil {
		return "", err
	}
	base := regexp.MustCompile(`(?m)^[ \t]*path: [^\r\n]+/base\.apk\r?\n[ \t]+arm64: \[status=([^\]]+)\]`)
	if match := base.FindStringSubmatch(dump); match != nil {
		return match[1], nil
	}
	apk, err := r.d.apkPath(appPackage)
	if err != nil {
		return "", err
	}
	path := filepath.Join(filepath.Dir(apk), "oat", "arm64", "base.odex")
	header, err := r.d.output("shell", "oatdump", "--header-only", "--oat-file="+path)
	if err != nil {
		return "", err
	}
	filter := regexp.MustCompile(`(?m)^compiler-filter = (\S+)\s*$`).FindStringSubmatch(header)
	if filter == nil {
		return "", fmt.Errorf("%s: no compiler-filter in OAT header", path)
	}
	return filter[1], nil
}

func (r *upstreamRun) checkUnchanged(frozen map[string]any) error {
	apk, err := r.d.installed(appPackage)
	if err != nil {
		return fmt.Errorf("check installed APK after run: %w", err)
	}
	if apk != frozen["apk"] {
		return fmt.Errorf("the installed APK changed during the run")
	}
	if test, ok := frozen["test_apk"]; ok {
		testAPK, err := r.d.installed(testPackage)
		if err != nil {
			return fmt.Errorf("check installed test APK after run: %w", err)
		}
		if testAPK != test {
			return fmt.Errorf("the installed test APK changed during the run")
		}
	}
	for target, digest := range frozen["elf"].(map[string]string) {
		if sum, err := fileDigest(r.targetPath(target)); err != nil || sum != digest {
			return fmt.Errorf("original ELF %s changed during the run", target)
		}
	}
	return nil
}

func (r *upstreamRun) targetPath(target string) string {
	if path, ok := r.binFiles[target]; ok {
		return path
	}
	return filepath.Join(r.bin, target)
}

func (r *upstreamRun) summarize(frozen map[string]any, reports []targetReport) (int, error) {
	type scope struct {
		Total   int      `json:"total"`
		Pass    int      `json:"pass"`
		Targets []string `json:"targets"`
	}
	scopes := map[string]*scope{}
	failed := []string{}
	for _, report := range reports {
		source := r.policies[report.Target].BudgetSource
		if scopes[source] == nil {
			scopes[source] = &scope{}
		}
		scopes[source].Total++
		scopes[source].Targets = append(scopes[source].Targets, report.Target)
		if report.RC == 0 {
			scopes[source].Pass++
		} else {
			failed = append(failed, report.Target)
		}
	}
	sort.Strings(failed)
	summary := upstreamSummary{Total: len(reports), Pass: len(reports) - len(failed), Failed: failed,
		APK: frozen["apk"].(string), CLI: frozen["cli"].(string), Targets: reports, Scopes: scopes}
	if err := writeJSON(filepath.Join(r.t.report, "summary.json"), summary); err != nil {
		return 0, err
	}
	fmt.Printf("%s 4 KiB: pass=%d fail=%d total=%d; results: %s\n", r.arch, summary.Pass, len(failed), summary.Total, r.t.report)
	return len(failed), nil
}

type upstreamSummary struct {
	Total   int            `json:"total"`
	Pass    int            `json:"pass"`
	Failed  []string       `json:"failed"`
	APK     string         `json:"apk"`
	CLI     string         `json:"cli"`
	Targets []targetReport `json:"targets"`
	Scopes  any            `json:"scopes"`
}

func fileDigest(path string) (string, error) {
	file, err := os.Open(path)
	if err != nil {
		return "", err
	}
	defer func() { _ = file.Close() }()
	sum := sha256.New()
	if _, err := io.Copy(sum, file); err != nil {
		return "", err
	}
	return hex.EncodeToString(sum.Sum(nil)), nil
}

// validDigest reports whether value is a SHA-256 in the form fileDigest returns.
func validDigest(value string) bool {
	if len(value) != 64 {
		return false
	}
	_, err := hex.DecodeString(value)
	return err == nil
}

func readJSON(path string, value any) error {
	data, err := os.ReadFile(path)
	if err != nil {
		return err
	}
	return json.Unmarshal(data, value)
}

func writeJSON(path string, value any) error {
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	encoded, err := json.MarshalIndent(value, "", "  ")
	if err != nil {
		return err
	}
	return os.WriteFile(path, append(encoded, '\n'), 0o644)
}
