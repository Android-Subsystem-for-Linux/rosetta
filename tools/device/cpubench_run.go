package main

import (
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"time"
)

// cpubenchRuns holds each benchmark's arguments and unit; all are single-threaded compute loads
// that report their own score.
var cpubenchRuns = map[string]struct {
	arguments []string
	unit      string
	higher    bool
}{
	// CoreMark's official performance run: iterations scale automatically, and the program
	// rejects runs shorter than 10 seconds.
	"coremark": {[]string{"0x0", "0x0", "0x66", "0", "7", "1", "2000"}, "iterations/s", true},
	// SciMark2 runs each kernel for at least 2 seconds by default.
	"scimark2": {nil, "MFlops", true},
	"7zz":      {[]string{"b", "1", "-mmt1", "-md22"}, "MIPS", true},
	// --verify hashes every query result; all sides must agree.
	"speedtest1": {[]string{"--memdb", "--size", "100", "--verify"}, "s", false},
}

var cpubenchBox64 = []string{"BOX64_LOG=0", "BOX64_NOBANNER=1", "BOX64_NORCFILES=1", "BOX64_DYNACACHE=0"}

var cpubenchGuestLibs = []string{
	"ld-linux-aarch64.so.1", "libc.so.6", "libm.so.6", "libdl.so.2",
	"libpthread.so.0", "libresolv.so.2", "librt.so.1", "libgcc_s.so.1",
}

type cpubench struct {
	t          *tool
	d          *device
	peers      map[string]string
	sides      []string
	benchmarks []string
	rounds     int
	checks     map[string]string
	records    []map[string]any
}

// runCPUBench measures the public CPU benchmarks on native A64, native Box64 and shim Hosted
// peers, alternating the sides inside each benchmark and reversing them every other round.
func runCPUBench(t *tool, arguments []string) error {
	set := t.flags("-mask MASK [-driver HOSTED_PROBE -peer LABEL=PATH...] [-side SIDE]... [-bench NAME]... [-rounds 3]")
	c := &cpubench{t: t, peers: map[string]string{}, checks: map[string]string{}}
	driver := set.String("driver", "", "hosted-probe built from shim/tools/hosted-tests/cmd")
	var peers, sides, benchmarks values
	set.Func("peer", "LABEL=PATH of a hosted_peer to measure; repeatable", peers.Set)
	set.Func("side", "native, box64, a64:LABEL or x64:LABEL; repeatable", func(v string) error { sides = append(sides, v); return nil })
	set.Func("bench", "coremark, scimark2, 7zz or speedtest1; repeatable", func(v string) error { benchmarks = append(benchmarks, v); return nil })
	set.IntVar(&c.rounds, "rounds", 3, "rounds")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	labels := []string{}
	for _, peer := range peers {
		label, path, _ := strings.Cut(peer, "=")
		if !regexp.MustCompile(`^[a-z0-9-]+$`).MatchString(label) || c.peers[label] != "" {
			return fmt.Errorf("-peer labels must be unique and match [a-z0-9-]+: %s", peer)
		}
		c.peers[label] = t.path(path)
		labels = append(labels, label)
	}
	c.sides = sides
	if len(c.sides) == 0 {
		c.sides = []string{"native", "box64"}
		for _, label := range labels {
			c.sides = append(c.sides, "a64:"+label, "x64:"+label)
		}
	}
	for _, side := range c.sides {
		isa, label, hosted := strings.Cut(side, ":")
		if side != "native" && side != "box64" && (!hosted || (isa != "a64" && isa != "x64") || c.peers[label] == "") {
			return fmt.Errorf("unknown -side %s", side)
		}
	}
	if c.benchmarks = benchmarks; len(c.benchmarks) == 0 {
		c.benchmarks = []string{"coremark", "scimark2", "7zz", "speedtest1"}
	}
	for _, name := range c.benchmarks {
		if _, ok := cpubenchRuns[name]; !ok {
			return fmt.Errorf("unknown -bench %s", name)
		}
	}
	switch {
	case t.mask == "" || c.rounds < 1:
		return fmt.Errorf("give a -mask of at least two CPUs and a positive -rounds")
	case len(c.peers) > 0 && *driver == "":
		return fmt.Errorf("shim sides need -driver")
	}
	var err error
	if c.d, err = t.open(); err != nil {
		return err
	}
	defer c.d.close()
	if err := c.prepare(t.path(*driver)); err != nil {
		return err
	}
	for round := range c.rounds {
		order := slices.Clone(c.sides)
		if round%2 == 1 {
			slices.Reverse(order)
		}
		for _, benchmark := range c.benchmarks {
			for _, side := range order {
				record, err := c.measure(round, benchmark, side)
				if err != nil {
					return err
				}
				c.records = append(c.records, record)
				if err := writeJSON(filepath.Join(t.report, "records.json"), c.records); err != nil {
					return err
				}
			}
		}
	}
	return c.summarize()
}

func (c *cpubench) shell(command string) string {
	out, _ := c.d.output("shell", command)
	return strings.TrimSpace(out)
}

// pushChecked copies a file or a directory to the device and compares the SHA-256 of every file.
func (c *cpubench) pushChecked(local, name string) error {
	remote := c.d.path(name)
	if _, err := c.d.output("push", local, remote); err != nil {
		return err
	}
	expected := map[string]string{}
	err := filepath.WalkDir(local, func(path string, entry os.DirEntry, err error) error {
		if err != nil || !entry.Type().IsRegular() {
			return err
		}
		relative, _ := filepath.Rel(local, path)
		key := remote
		if relative != "." {
			key = remote + "/" + filepath.ToSlash(relative)
		}
		expected[key], err = fileDigest(path)
		return err
	})
	if err != nil {
		return err
	}
	actual := map[string]string{}
	for _, line := range strings.Split(c.shell("find "+remote+" -type f -exec sha256sum {} +"), "\n") {
		if fields := strings.Fields(line); len(fields) == 2 {
			actual[fields[1]] = fields[0]
		}
	}
	if !sameJSON(expected, actual) {
		return fmt.Errorf("pushed %s differs from %s", remote, local)
	}
	return nil
}

func (c *cpubench) prepare(driver string) error {
	hosted := len(c.peers) > 0
	targets := make([]string, 0, len(c.benchmarks)*2+1)
	for _, bench := range c.benchmarks {
		targets = append(targets,
			"//tests/bench/cpubench:"+bench+"_aarch64",
			"//tests/bench/cpubench:"+bench+"_x86_64",
		)
	}
	needBox64 := slices.Contains(c.sides, "box64")
	if needBox64 {
		targets = append(targets, "//tests/bench/cpubench:native_box64")
	}
	outputs, _, err := c.t.bazelBuildOutputs("", targets...)
	if err != nil {
		return err
	}

	libcPath, err := resolveRunfile(rlocGuestLibc)
	if err != nil {
		return err
	}
	glibcDir := filepath.Dir(libcPath)

	stage, err := os.MkdirTemp("", "cpubench-stage-*")
	if err != nil {
		return err
	}
	defer func() { _ = os.RemoveAll(stage) }()

	refDir := filepath.Join(stage, "ref")
	binDir := filepath.Join(stage, "bin")
	binaries := map[string]string{}
	guestLibs := map[string]string{}

	for _, lib := range cpubenchGuestLibs {
		src := filepath.Join(glibcDir, lib)
		if err := copyFile(src, filepath.Join(refDir, "lib", lib), 0o755); err != nil {
			return err
		}
		if guestLibs[lib], err = fileDigest(src); err != nil {
			return err
		}
	}
	var nativeBox64SHA string
	if needBox64 {
		box64Path, err := firstTargetOutput(outputs, "//tests/bench/cpubench:native_box64")
		if err != nil {
			return err
		}
		if err := copyFile(box64Path, filepath.Join(refDir, "box64"), 0o755); err != nil {
			return err
		}
		if nativeBox64SHA, err = fileDigest(box64Path); err != nil {
			return err
		}
	}
	for _, bench := range c.benchmarks {
		for _, isa := range []string{"aarch64", "x86_64"} {
			src, err := firstTargetOutput(outputs, "//tests/bench/cpubench:"+bench+"_"+isa)
			if err != nil {
				return err
			}
			name := bench + "-" + isa
			if err := copyFile(src, filepath.Join(binDir, name), 0o755); err != nil {
				return err
			}
			if binaries[name], err = fileDigest(src); err != nil {
				return err
			}
		}
	}

	if err := c.pushChecked(refDir, "ref"); err != nil {
		return err
	}
	if err := c.pushChecked(binDir, "bin"); err != nil {
		return err
	}

	identity := map[string]any{
		"device":            c.t.serial,
		"kernel":            c.shell("uname -r"),
		"cpu_mask":          c.t.mask,
		"rounds":            c.rounds,
		"sides":             c.sides,
		"box64_environment": cpubenchBox64,
		"peers":             map[string]string{},
		"binaries":          binaries,
		"guest_glibc":       guestLibs,
	}
	if nativeBox64SHA != "" {
		identity["native_box64_sha256"] = nativeBox64SHA
	}
	if hosted {
		for isa, rootName := range map[string]string{"aarch64": "rootfs-a64", "x86_64": "rootfs-x64"} {
			rootDir := filepath.Join(stage, rootName)
			for _, bench := range c.benchmarks {
				if err := copyFile(filepath.Join(binDir, bench+"-"+isa), filepath.Join(rootDir, "cpu", bench), 0o755); err != nil {
					return err
				}
			}
			if isa == "aarch64" {
				for _, lib := range cpubenchGuestLibs {
					if err := copyFile(filepath.Join(glibcDir, lib), filepath.Join(rootDir, "lib", lib), 0o755); err != nil {
						return err
					}
				}
			}
			if err := c.pushChecked(rootDir, rootName); err != nil {
				return err
			}
		}
		if err := c.d.push(driver, "hosted-probe"); err != nil {
			return err
		}
		if err := c.t.pushAndroidLibs(c.d, "android_release", "//framework/mimalloc:libmimalloc_so", "//framework/zstd:libzstd_so"); err != nil {
			return err
		}
		identity["driver"], _ = fileDigest(driver)
		for label, path := range c.peers {
			if err := c.d.push(path, "peer-"+label); err != nil {
				return err
			}
			identity["peers"].(map[string]string)[label], _ = fileDigest(path)
		}
	}
	properties := map[string]string{}
	for _, key := range []string{"ro.product.model", "ro.hardware", "ro.build.version.sdk", "ro.build.fingerprint"} {
		properties[key] = c.shell("getprop " + key)
	}
	identity["properties"] = properties
	benchmarks := map[string][]string{}
	for _, name := range c.benchmarks {
		benchmarks[name] = cpubenchRuns[name].arguments
	}
	identity["benchmarks"] = benchmarks
	head, _ := exec.Command("git", "-C", c.t.root, "rev-parse", "HEAD").Output()
	identity["repository_head"] = strings.TrimSpace(string(head))
	return writeJSON(filepath.Join(c.t.report, "identity.json"), identity)
}

func (c *cpubench) command(side, benchmark string) string {
	arguments := cpubenchRuns[benchmark].arguments
	loader := []string{"ref/lib/ld-linux-aarch64.so.1", "--library-path", "ref/lib"}
	cd := "cd " + c.d.dir + " && "
	var program []string
	switch side {
	case "native":
		program = append(append(loader, "bin/"+benchmark+"-aarch64"), arguments...)
	case "box64":
		program = append(append(append(append([]string{"env"}, cpubenchBox64...), loader...),
			"ref/box64", "bin/"+benchmark+"-x86_64"), arguments...)
	default:
		isa, label, _ := strings.Cut(side, ":")
		program = append([]string{"env", "LD_LIBRARY_PATH=" + c.d.dir, "./hosted-probe", "-peer", "./peer-" + label, "-rootfs", "./rootfs-" + isa,
			"-data-dir", "./data", "-result", "./result.json", "-log", "./hosted.log", "-stdout", "./out.txt",
			"-stderr", "./err.txt", "-timeout", "30m", "--", "/cpu/" + benchmark}, arguments...)
		// Every run starts from an empty dataDir, without the previous persistent translations.
		return cd + "rm -rf data out.txt err.txt result.json && mkdir data && " +
			quote(append([]string{"taskset", c.t.mask}, program...)) + " > /dev/null 2> driver.txt"
	}
	return cd + quote(append([]string{"taskset", c.t.mask}, program...)) + " > out.txt 2> err.txt"
}

func (c *cpubench) measure(round int, benchmark, side string) (map[string]any, error) {
	label := fmt.Sprintf("%d-%s-%s", round, benchmark, strings.ReplaceAll(side, ":", "-"))
	if !strings.Contains(c.shell("dumpsys power"), "mWakefulness=Awake") {
		return nil, fmt.Errorf("the device is asleep; big cores are throttled while the screen is off")
	}
	directory := filepath.Join(c.t.report, label)
	if err := os.MkdirAll(directory, 0o755); err != nil {
		return nil, err
	}
	started := time.Now()
	command := c.d.adb("shell", c.command(side, benchmark))
	rc, timedOut := 1, false
	if err := command.Start(); err == nil {
		rc, timedOut = waitUntil(command, time.Now().Add(40*time.Minute))
	}
	record := map[string]any{"round": round, "benchmark": benchmark, "side": side, "exit": rc,
		"host_seconds": time.Since(started).Seconds()}
	read := func(name string) []byte {
		out, _ := c.d.output("shell", "cat "+c.d.path(name))
		return []byte(out)
	}
	output := read("out.txt")
	if err := os.WriteFile(filepath.Join(directory, "stdout"), output, 0o644); err != nil {
		return nil, err
	}
	if err := os.WriteFile(filepath.Join(directory, "stderr"), read("err.txt"), 0o644); err != nil {
		return nil, err
	}
	failed := rc != 0 || timedOut
	if strings.Contains(side, ":") {
		var hosted map[string]any
		_ = json.Unmarshal(read("result.json"), &hosted) // a missing result fails the sample below
		record["hosted"] = hosted
		if exit, _ := hosted["guest_exit"].(float64); exit != 0 || hosted["guest_exit"] == nil {
			failed = true
		}
		if failed {
			// Only failed samples keep the full Sentry and executor logs.
			_ = os.WriteFile(filepath.Join(directory, "driver.txt"), read("driver.txt"), 0o644)
			_ = os.WriteFile(filepath.Join(directory, "hosted.log"), read("hosted.log"), 0o644)
		}
	}
	if err := writeJSON(filepath.Join(directory, "result.json"), record); err != nil {
		return nil, err
	}
	if failed {
		return nil, fmt.Errorf("%s failed; see %s", label, directory)
	}
	score, check, err := cpubenchScore(benchmark, string(output))
	if err != nil {
		return nil, fmt.Errorf("%s: %w", label, err)
	}
	if previous, ok := c.checks[benchmark]; ok && previous != check {
		return nil, fmt.Errorf("%s: check value %q differs from %q", label, check, previous)
	}
	c.checks[benchmark] = check
	record["score"] = score
	fmt.Printf("%s %g %s\n", label, score, cpubenchRuns[benchmark].unit)
	return record, nil
}

// cpubenchScore reads the score the program printed and the value that must agree across sides.
func cpubenchScore(benchmark, output string) (float64, string, error) {
	field := func(pattern string) (string, error) {
		match := regexp.MustCompile("(?m)" + pattern).FindStringSubmatch(output)
		if match == nil {
			return "", fmt.Errorf("missing %q", pattern)
		}
		return match[1], nil
	}
	number := func(pattern string) (float64, error) {
		text, err := field(pattern)
		if err != nil {
			return 0, err
		}
		return strconv.ParseFloat(text, 64)
	}
	switch benchmark {
	case "coremark":
		if !strings.Contains(output, "Correct operation validated.") {
			return 0, "", fmt.Errorf("result not validated")
		}
		crcs := regexp.MustCompile(`(?m)^(?:seedcrc|\[0\]crc(?:list|matrix|state))\s*: (0x[0-9a-f]+)$`).FindAllString(output, -1)
		score, err := number(`^Iterations/Sec\s*: ([0-9.]+)$`)
		return score, strings.Join(crcs, " "), err
	case "scimark2":
		for _, kernel := range []string{"FFT", "SOR", "MonteCarlo", "Sparse matmult", "LU"} {
			if _, err := number("^" + kernel + `:?\s+Mflops:\s+([0-9.]+)`); err != nil {
				return 0, "", err
			}
		}
		score, err := number(`^Composite Score:\s+([0-9.]+)$`)
		return score, "", err
	case "7zz":
		if strings.Contains(output, "ERROR") {
			return 0, "", fmt.Errorf("the benchmark reported an error")
		}
		score, err := number(`^Tot:\s+\d+\s+\d+\s+(\d+)\s*$`)
		return score, "", err
	}
	score, err := number(`^\s+TOTAL\.+\s+([0-9.]+)s$`)
	if err != nil {
		return 0, "", err
	}
	hash, err := field(`^Verification Hash: (.+)$`)
	return score, hash, err
}

func (c *cpubench) summarize() error {
	summary := map[string]any{}
	for _, benchmark := range c.benchmarks {
		spec := cpubenchRuns[benchmark]
		samples, medians := map[string][]float64{}, map[string]float64{}
		for _, side := range c.sides {
			for _, record := range c.records {
				if record["benchmark"] == benchmark && record["side"] == side {
					samples[side] = append(samples[side], record["score"].(float64))
				}
			}
			medians[side] = median(samples[side])
		}
		speed := func(side, reference string) float64 {
			if ratio := medians[side] / medians[reference]; spec.higher {
				return ratio
			} else {
				return 1 / ratio
			}
		}
		item := map[string]any{"unit": spec.unit, "higher_is_better": spec.higher, "samples": samples, "median": medians}
		line := benchmark + " " + spec.unit
		for _, side := range c.sides {
			line += fmt.Sprintf(" %s=%.2f", side, medians[side])
		}
		fmt.Println(line)
		for _, comparison := range []struct {
			key, reference, prefix string
		}{{"speed_vs_native", "native", ""}, {"speed_vs_box64", "box64", "x64:"}} {
			if _, ok := medians[comparison.reference]; !ok {
				continue
			}
			speeds := map[string]float64{}
			text := "   " + comparison.key
			for _, side := range c.sides {
				if side != comparison.reference && strings.HasPrefix(side, comparison.prefix) {
					speeds[side] = speed(side, comparison.reference)
					text += fmt.Sprintf(" %s=%.3f", side, speeds[side])
				}
			}
			if len(speeds) > 0 {
				item[comparison.key] = speeds
				fmt.Println(text)
			}
		}
		summary[benchmark] = item
	}
	return writeJSON(filepath.Join(c.t.report, "summary.json"), summary)
}

func median(values []float64) float64 {
	sorted := slices.Sorted(slices.Values(values))
	if len(sorted) == 0 {
		return 0
	}
	if middle := len(sorted) / 2; len(sorted)%2 == 1 {
		return sorted[middle]
	}
	return (sorted[len(sorted)/2-1] + sorted[len(sorted)/2]) / 2
}
