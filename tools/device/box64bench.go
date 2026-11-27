package main

import (
	"bufio"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Debian's arm64 box64 package is the unmodified Box64 control; its glibc and libgcc are the
// product's own files.
const (
	box64Deb    = "box64_0.4.3-3+dfsg-1_arm64.deb"
	box64DebSHA = "136cf47a54345d180cdcdb61ac320717d50047d6c0d13ca5e3f6335cd7e1bdbf"
	benchFlags  = "-O3 -mcpu=baseline -ffp-contract=off"
)

var box64Libraries = []string{"ld-linux-aarch64.so.1", "libc.so.6", "libm.so.6", "libdl.so.2",
	"libpthread.so.0", "libresolv.so.2", "librt.so.1", "libgcc_s.so.1"}

// runBox64BenchBuild builds the shared C benchmark for A64 (static musl) and x64 (glibc) and
// prepares the native Box64 control from the Debian package.
func runBox64BenchBuild(t *tool, arguments []string) error {
	set := flag.NewFlagSet(t.name, flag.ExitOnError)
	deb := set.String("box64-deb", "", "path of "+box64Deb+" (required)")
	zig := set.String("zig", "zig", "Zig compiler")
	if err := set.Parse(arguments); err != nil {
		return err
	}
	if *deb == "" {
		set.Usage()
		return exitCode(2)
	}
	if sum, err := fileDigest(t.path(*deb)); err != nil || sum != box64DebSHA {
		return fmt.Errorf("%s is not %s: %v", *deb, box64Deb, err)
	}
	build := filepath.Join(t.root, "tests/build/box64bench")
	reference := filepath.Join(build, "native-reference")
	if err := extractBox64(t.path(*deb), reference); err != nil {
		return err
	}
	// ./gradlew :core:stageRuntimeAssets
	product := filepath.Join(t.root, "core/assets/files/uncompressed/xta64/lib")
	for _, name := range box64Libraries {
		data, err := os.ReadFile(filepath.Join(product, name))
		if err != nil {
			return err
		}
		if err := os.WriteFile(filepath.Join(reference, "lib", name), data, 0o755); err != nil {
			return err
		}
	}
	files := map[string]string{}
	err := filepath.WalkDir(reference, func(path string, entry os.DirEntry, err error) error {
		if err != nil || !entry.Type().IsRegular() || entry.Name() == "identity.json" {
			return err
		}
		relative, _ := filepath.Rel(reference, path)
		files[relative], err = fileDigest(path)
		return err
	})
	if err != nil {
		return err
	}
	identity := map[string]any{"packages": map[string]string{"BOX64": box64DebSHA}, "files": files}
	if err := writeJSON(filepath.Join(reference, "identity.json"), identity); err != nil {
		return err
	}
	binaries := map[string]string{}
	for _, target := range []struct{ name, triple string }{{"a64", "aarch64-linux-musl"}, {"x64", "x86_64-linux-gnu"}} {
		output := filepath.Join(build, "bin", "bench-"+target.name)
		arguments := append([]string{"cc", "-target", target.triple}, strings.Fields(benchFlags)...)
		arguments = append(arguments, "-Wall", "-Wextra", "-Werror",
			filepath.Join(t.root, "tests/bench/box64bench/bench.c"), "-o", output)
		if target.name == "a64" {
			arguments = append(arguments, "-static")
		}
		if err := os.MkdirAll(filepath.Dir(output), 0o755); err != nil {
			return err
		}
		compile := exec.Command(*zig, arguments...)
		compile.Env = append(os.Environ(), "ZIG_GLOBAL_CACHE_DIR="+filepath.Join(t.root, "tests/build/zig-cache"))
		compile.Stderr = os.Stderr
		if err := run(compile); err != nil {
			return err
		}
		if binaries["bench-"+target.name], err = fileDigest(output); err != nil {
			return err
		}
	}
	version, err := exec.Command(*zig, "version").Output()
	if err != nil {
		return err
	}
	return writeJSON(filepath.Join(build, "bin", "build.json"), map[string]any{
		"compiler": "zig " + strings.TrimSpace(string(version)),
		"flags":    benchFlags + "; ARM64 static musl, x64 glibc", "binaries": binaries})
}

// extractBox64 copies box64 and its rc file out of the package's data archive.
func extractBox64(deb, reference string) error {
	scratch, err := os.MkdirTemp("", "box64-deb")
	if err != nil {
		return err
	}
	defer os.RemoveAll(scratch)
	members, err := exec.Command("ar", "-t", deb).Output()
	if err != nil {
		return err
	}
	var data string
	for _, member := range strings.Fields(string(members)) {
		if strings.HasPrefix(member, "data.tar.") {
			data = member
		}
	}
	unpack := exec.Command("ar", "-x", deb, data)
	unpack.Dir = scratch
	if err := run(unpack); err != nil {
		return err
	}
	if err := run(exec.Command("tar", "-xf", filepath.Join(scratch, data), "-C", scratch)); err != nil {
		return err
	}
	if err := os.MkdirAll(filepath.Join(reference, "lib"), 0o755); err != nil {
		return err
	}
	for source, name := range map[string]string{"usr/bin/box64": "box64", "etc/box64.box64rc": "box64rc"} {
		data, err := os.ReadFile(filepath.Join(scratch, source))
		if err != nil {
			return err
		}
		if err := os.WriteFile(filepath.Join(reference, name), data, 0o755); err != nil {
			return err
		}
	}
	return nil
}

// box64Bench measures one benchmark ELF pair on native A64, native Box64 and, unless
// nativeOnly, the installed APK.
type box64Bench struct {
	t             *tool
	d             *device
	build         string
	private, root string
	runsc         string
	cpus          []int
	passes        int
	repetitions   int
	modes         []string
	inspect       bool
	nativeOnly    bool
	sides         []string
	nice          int
}

func runBox64Bench(t *tool, arguments []string) error {
	set := t.flags("-mode MODE... (-cpu N... | -unbound) [-passes 6] [-repetitions 2] [-native-only] [-skip-thread-inspection]")
	b := &box64Bench{t: t, build: filepath.Join(t.root, "tests/build/box64bench")}
	set.Func("cpu", "fixed CPU of the execution thread; repeatable", func(value string) error {
		cpu, err := strconv.Atoi(value)
		if err != nil || cpu < 0 || cpu > 63 {
			return fmt.Errorf("not a CPU 0..63")
		}
		b.cpus = append(b.cpus, cpu)
		return nil
	})
	set.Func("mode", "compute, syscall, business or startup; repeatable", func(value string) error {
		if !contains([]string{"compute", "syscall", "business", "startup"}, value) {
			return fmt.Errorf("unknown mode")
		}
		b.modes = append(b.modes, value)
		return nil
	})
	unbound := set.Bool("unbound", false, "use the common 0xff mask of all eight CPUs; no fixed-core claim")
	set.IntVar(&b.passes, "passes", 6, "passes of each kernel, 2..20")
	set.IntVar(&b.repetitions, "repetitions", 2, "repetitions; odd ones reverse the order")
	skip := set.Bool("skip-thread-inspection", false, "business end-to-end only: release the stdin gates at once")
	set.BoolVar(&b.nativeOnly, "native-only", false, "native ARM64 and Box64 only, nice 0, no APK or containers")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	switch {
	case *unbound == (len(b.cpus) > 0) || len(b.modes) == 0:
		return fmt.Errorf("give -mode and exactly one of -cpu or -unbound")
	case b.passes < 2 || b.passes > 20 || b.repetitions < 1:
		return fmt.Errorf("-passes must be 2..20 and -repetitions positive")
	case *skip && (len(b.modes) != 1 || b.modes[0] != "business" || !*unbound):
		return fmt.Errorf("-skip-thread-inspection needs -mode business alone and -unbound")
	}
	if *unbound {
		b.cpus = []int{-1}
	}
	b.inspect = !*skip
	b.sides = []string{"native-a64", "native-box64"}
	if !b.nativeOnly {
		b.sides = append(b.sides, "guest-a64", "guest-x64")
		b.nice = 1
	}
	b.runsc = filepath.Join(t.root, "core/build/bin/runsc")
	var err error
	if b.d, err = t.open(); err != nil {
		return err
	}
	defer b.d.close()
	b.private = "files/" + filepath.Base(b.d.dir)
	b.root = "/data/user/0/" + appPackage + "/" + b.private
	if !b.nativeOnly {
		defer b.d.output("shell", quote([]string{"run-as", appPackage, "rm", "-rf", b.private}))
	}
	apk, err := b.prepare()
	if err != nil {
		return err
	}
	return b.run(apk)
}

func (b *box64Bench) app(argv ...string) (string, error) {
	out, err := b.d.output("shell", quote(append([]string{"run-as", appPackage}, argv...)))
	return strings.TrimSpace(out), err
}

func (b *box64Bench) shell(argv ...string) string {
	out, _ := b.d.output("shell", quote(argv))
	return strings.TrimSpace(out)
}

func (b *box64Bench) prepare() (string, error) {
	if _, err := b.d.output("push", filepath.Join(b.build, "native-reference"), b.d.path("reference")); err != nil {
		return "", err
	}
	if !b.nativeOnly {
		var directories []string
		for _, name := range []string{"bin", "proc", "sys", "dev", "tmp", "home", "var/cache"} {
			directories = append(directories, b.private+"/"+name)
		}
		if _, err := b.app(append([]string{"mkdir", "-p"}, directories...)...); err != nil {
			return "", err
		}
	}
	binaries := map[string]string{}
	for _, name := range []string{"bench-a64", "bench-x64"} {
		local := filepath.Join(b.build, "bin", name)
		sum, err := fileDigest(local)
		if err != nil {
			return "", err
		}
		binaries[name] = sum
		if err := b.d.push(local, name); err != nil {
			return "", err
		}
		if !b.nativeOnly {
			if _, err := b.app("cp", b.d.path(name), b.private+"/bin/"+name); err != nil {
				return "", err
			}
			if copied, _ := b.app("sha256sum", b.private+"/bin/"+name); !strings.HasPrefix(copied, sum) {
				return "", fmt.Errorf("staged %s differs from %s", name, local)
			}
		}
	}
	identity := map[string]any{"device": b.t.serial, "api": b.shell("getprop", "ro.build.version.sdk"),
		"model": b.shell("getprop", "ro.product.model"), "soc": b.shell("getprop", "ro.soc.model"),
		"passes": b.passes, "cpus": b.cpus, "host_nice": b.nice, "sides": b.sides, "thread_inspection": b.inspect,
		"repetitions": b.repetitions, "modes": b.modes, "binaries": binaries,
		"box64_reference": strings.Fields(b.shell("sha256sum", b.d.path("reference/box64")) + " ")[0],
		"scope":           "same-device shared algorithms; compute timer excludes preparation and syscalls; native CPU clocks use actual host execution TID; guest CPU clock is virtual",
		"cache":           "fresh native Box64 cache folder per run, reused across repetitions; App shared DBT cache retained when included; first pass is not guaranteed disk-cold"}
	for key, path := range map[string]string{"build": "bin/build.json", "native_reference": "native-reference/identity.json"} {
		var value any
		data, err := os.ReadFile(filepath.Join(b.build, path))
		if err == nil {
			err = json.Unmarshal(data, &value)
		}
		if err != nil {
			return "", fmt.Errorf("%s: %w; run ./gradlew device --args='box64bench-build ...'", path, err)
		}
		identity[key] = value
	}
	source, _ := fileDigest(filepath.Join(b.t.root, "tests/bench/box64bench/bench.c"))
	identity["source"] = source
	var apk string
	if !b.nativeOnly {
		var err error
		if apk, err = (&upstreamRun{d: b.d}).installed(appPackage); err != nil {
			return "", err
		}
		if identity["runsc"], err = fileDigest(b.runsc); err != nil {
			return "", err
		}
	}
	identity["apk"] = apk
	for _, cpu := range b.cpus {
		if cpu >= 0 {
			midr := b.shell("cat", fmt.Sprintf("/sys/devices/system/cpu/cpu%d/regs/identification/midr_el1", cpu))
			if err := os.WriteFile(filepath.Join(b.t.report, fmt.Sprintf("cpu%d-info.txt", cpu)), []byte(midr), 0o644); err != nil {
				return "", err
			}
		}
	}
	return apk, writeJSON(filepath.Join(b.t.report, "identity.json"), identity)
}

// threads lists the a64-exec-* threads of every Worker process.
func (b *box64Bench) threads() [][2]string {
	var threads [][2]string
	for _, line := range strings.Split(b.shell("ps", "-A", "-o", "PID,NAME"), "\n") {
		fields := strings.Fields(line)
		if len(fields) < 2 || !strings.HasPrefix(fields[1], appPackage+":worker") {
			continue
		}
		script := `for f in /proc/` + fields[0] + `/task/*/comm; do read n < "$f"; case "$n" in a64-exec-*) echo "$f";; esac; done`
		out, _ := b.app("sh", "-c", script)
		for _, path := range strings.Fields(out) {
			threads = append(threads, [2]string{fields[0], strings.Split(path, "/")[4]})
		}
	}
	return threads
}

type threadRecord struct {
	PID    string `json:"pid"`
	TID    string `json:"tid"`
	Mask   string `json:"mask"`
	Stat   string `json:"stat"`
	Status string `json:"status"`
}

// snapshot pins (when asked) and checks the affinity and nice of the actual execution threads.
func (b *box64Bench) snapshot(side, pid string, cpu int, pin bool) ([]threadRecord, error) {
	guest := strings.HasPrefix(side, "guest")
	threads := [][2]string{{pid, pid}}
	if guest {
		threads = b.threads()
	}
	if len(threads) == 0 {
		return nil, fmt.Errorf("no actual execution TID found")
	}
	command := func(argv ...string) string {
		if guest {
			out, _ := b.app(argv...)
			return out
		}
		return b.shell(argv...)
	}
	var records []threadRecord
	for _, thread := range threads {
		if cpu >= 0 && pin {
			command("taskset", "-p", strconv.FormatUint(1<<cpu, 16), thread[1])
		}
		task := "/proc/" + thread[0] + "/task/" + thread[1]
		status := command("cat", task+"/status")
		mask := ""
		for _, line := range strings.Split(status, "\n") {
			if value, ok := strings.CutPrefix(line, "Cpus_allowed:"); ok {
				mask = strings.TrimSpace(value)
			}
		}
		allowed, _ := strconv.ParseUint(strings.ReplaceAll(mask, ",", ""), 16, 64)
		if (cpu >= 0 && allowed != 1<<cpu) || (cpu < 0 && allowed != 0xff) {
			return nil, fmt.Errorf("execution thread %s has CPU mask %s", thread[1], mask)
		}
		stat := command("cat", task+"/stat")
		_, rest, _ := strings.Cut(stat[strings.LastIndex(stat, ")"):], " ")
		if fields := strings.Fields(rest); len(fields) < 17 || fields[16] != strconv.Itoa(b.nice) {
			return nil, fmt.Errorf("execution thread %s nice differs from %d: %s", thread[1], b.nice, stat)
		}
		records = append(records, threadRecord{thread[0], thread[1], mask, stat, status})
	}
	return records, nil
}

func (b *box64Bench) command(side, mode string, cpu int, directory, id string) ([]string, error) {
	arguments := []string{mode, strconv.Itoa(b.passes)}
	if strings.HasPrefix(side, "guest") {
		config := map[string]any{"ociVersion": "1.0.2", "root": map[string]string{"path": b.root},
			"process": map[string]any{"args": append([]string{"/bin/bench-" + strings.TrimPrefix(side, "guest-")}, arguments...),
				"env": []string{"HOME=/home", "PATH=/bin", "BOX64_NOBANNER=1", "BOX64_LOG=0"}, "cwd": "/"},
			"mounts": []map[string]string{{"destination": "/proc", "type": "proc"}, {"destination": "/sys", "type": "sysfs"},
				{"destination": "/tmp", "type": "tmpfs"}, {"destination": "/dev", "type": "devtmpfs"}}}
		if err := writeJSON(filepath.Join(directory, "config.json"), config); err != nil {
			return nil, err
		}
		return []string{b.runsc, "--device", b.t.serial, "run", "--bundle", directory, id}, nil
	}
	reference := b.d.path("reference")
	program := []string{b.d.path("bench-a64")}
	if side == "native-box64" {
		program = []string{"env", "LD_LIBRARY_PATH=" + reference + "/lib", "BOX64_NOBANNER=1", "BOX64_LOG=0",
			"BOX64_RCFILE=" + reference + "/box64rc", "BOX64_DYNACACHE=1", "BOX64_DYNACACHE_FOLDER=" + b.d.path("cache"),
			reference + "/lib/ld-linux-aarch64.so.1", "--library-path", reference + "/lib",
			reference + "/box64", b.d.path("bench-x64")}
	}
	remote := append(program, arguments...)
	if cpu >= 0 {
		remote = append([]string{"taskset", strconv.FormatUint(1<<cpu, 16)}, remote...)
	}
	remote = append([]string{"nice", "-n", strconv.Itoa(b.nice)}, remote...)
	return []string{"adb", "-s", b.t.serial, "shell", "-T", quote(remote)}, nil
}

type benchResult struct {
	RC          int            `json:"rc"`
	Command     []string       `json:"command"`
	FirstOutput *float64       `json:"first_output_seconds"`
	Total       float64        `json:"total_seconds"`
	Before      []threadRecord `json:"threads_before"`
	After       []threadRecord `json:"threads_after"`
}

// measure runs one side and mode, answering the READY/DONE gates after checking the execution
// threads, and returns the JSON records the program printed.
func (b *box64Bench) measure(side, mode string, cpu, repetition int) ([]map[string]any, error) {
	label := fmt.Sprintf("%d-cpu%d-%s-%s", repetition, cpu, side, mode)
	directory := filepath.Join(b.t.report, label)
	if err := os.MkdirAll(directory, 0o755); err != nil {
		return nil, err
	}
	id := fmt.Sprintf("box64bench-%d", time.Now().UnixNano())
	argv, err := b.command(side, mode, cpu, directory, id)
	if err != nil {
		return nil, err
	}
	stderr, err := os.Create(filepath.Join(directory, "stderr"))
	if err != nil {
		return nil, err
	}
	defer stderr.Close()
	fmt.Println("START", label)
	process := exec.Command(argv[0], argv[1:]...)
	process.Env, process.Stderr = box64Environment(), stderr
	stdin, _ := process.StdinPipe()
	stdout, _ := process.StdoutPipe()
	result := benchResult{Command: argv}
	started := time.Now()
	if err := process.Start(); err != nil {
		return nil, err
	}
	lines, err := b.gates(side, cpu, stdout, stdin, started, &result)
	if err != nil {
		_ = process.Process.Kill()
	}
	rc, timedOut := waitUntil(process, time.Now().Add(20*time.Second))
	result.RC, result.Total = rc, time.Since(started).Seconds()
	if timedOut && err == nil {
		err = fmt.Errorf("%s did not exit", label)
	}
	if err != nil {
		if strings.HasPrefix(side, "guest") {
			for _, operation := range [][]string{{"kill", "--all", id, "9"}, {"delete", id}} {
				stop := exec.Command(b.runsc, append([]string{"--device", b.t.serial}, operation...)...)
				stop.Stdout, stop.Stderr = stderr, stderr
				_ = stop.Run()
			}
		}
		return nil, err
	}
	if err := os.WriteFile(filepath.Join(directory, "stdout"), []byte(strings.Join(lines, "\n")+"\n"), 0o644); err != nil {
		return nil, err
	}
	if err := writeJSON(filepath.Join(directory, "result.json"), result); err != nil {
		return nil, err
	}
	if result.RC != 0 {
		text, _ := os.ReadFile(filepath.Join(directory, "stderr"))
		return nil, fmt.Errorf("%s: exit %d: %s", label, result.RC, text)
	}
	var records []map[string]any
	for _, line := range lines {
		// Checksums are full 64-bit values; keep them exact.
		decoder := json.NewDecoder(strings.NewReader(line))
		decoder.UseNumber()
		var record map[string]any
		if strings.HasPrefix(line, "{") && decoder.Decode(&record) == nil {
			records = append(records, record)
		}
	}
	expected := map[string]int{"compute": (b.passes + 1) * 5, "syscall": b.passes * 3, "business": b.passes, "startup": 0}[mode]
	if len(records) != expected {
		return nil, fmt.Errorf("%s: %d records, expected %d", label, len(records), expected)
	}
	fmt.Println("PASS", label, len(records))
	return records, nil
}

// gates reads the program output for at most 30 minutes and answers its stdin gates.
func (b *box64Bench) gates(side string, cpu int, stdout io.Reader, stdin io.WriteCloser, started time.Time, result *benchResult) ([]string, error) {
	output := make(chan string)
	go func() {
		scanner := bufio.NewScanner(stdout)
		for scanner.Scan() {
			output <- strings.TrimSpace(scanner.Text())
		}
		close(output)
	}()
	deadline := time.After(30 * time.Minute)
	var lines []string
	pid := ""
	for {
		var line string
		var open bool
		select {
		case line, open = <-output:
		case <-deadline:
			return lines, fmt.Errorf("no output within 30 minutes")
		}
		if !open {
			return lines, nil
		}
		if result.FirstOutput == nil {
			first := time.Since(started).Seconds()
			result.FirstOutput = &first
		}
		lines = append(lines, line)
		var err error
		switch {
		case strings.HasPrefix(line, "READY "):
			pid = strings.Fields(line)[1]
			if b.inspect {
				result.Before, err = b.snapshot(side, pid, cpu, true)
			}
		case line == "DONE" && b.inspect:
			if result.After, err = b.snapshot(side, pid, cpu, false); err == nil && !sameThreads(result.Before, result.After) {
				err = fmt.Errorf("execution threads changed during the measurement")
			}
		default:
			continue
		}
		if err != nil {
			return lines, err
		}
		if _, err := stdin.Write([]byte("G")); err != nil {
			return lines, err
		}
	}
}

func sameThreads(a, b []threadRecord) bool {
	key := func(records []threadRecord) string {
		var ids []string
		for _, record := range records {
			ids = append(ids, record.PID+"/"+record.TID)
		}
		sort.Strings(ids)
		return strings.Join(ids, " ")
	}
	return key(a) == key(b)
}
