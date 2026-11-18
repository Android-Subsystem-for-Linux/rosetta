package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"math/big"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"time"
)

var a64benchKernels = []string{"call_chain", "call_tree", "callret", "cold_blocks", "cpu_int", "ibranch_mono",
	"ibranch_poly4", "rmw_adds", "rmw_regoffset", "rmw_run", "simd_regoffset", "sp_dense"}

const a64benchRootfs = "files/bench-rootfs"

type a64bench struct {
	t   *tool
	d   *device
	elf string
}

// runA64Bench alternates the same static a64bench ELF between the device shell and a container
// of the installed APK, and compares the twelve fixed DBT kernels round by round.
func runA64Bench(t *tool, arguments []string) error {
	set := t.flags("[-apk APK] [-staged] [-rounds 2] [-iterations N] [-cold-blocks N] [-raw 'SUBCOMMAND ARGS']")
	apk := set.String("apk", "", "clear the app data and install this APK over the current one first")
	staged := set.Bool("staged", false, "keep the rootfs a debug install staged earlier (release APKs refuse run-as)")
	rounds := set.Int("rounds", 2, "rounds; odd ones run the container first")
	iterations := set.String("iterations", "10000000", "iterations of the compute and branch kernels")
	cold := set.String("cold-blocks", "4096", "distinct entries of cold_blocks")
	raw := set.String("raw", "", "only run this a64bench subcommand in the container and print its output")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	if *apk != "" && *staged {
		return fmt.Errorf("-staged keeps an earlier rootfs; it cannot go with -apk")
	}
	b := &a64bench{t: t}
	var err error
	if b.elf, err = b.buildELF(); err != nil {
		return err
	}
	if b.d, err = t.open(); err != nil {
		return err
	}
	defer b.d.close()
	identity, err := b.prepare(t.path(*apk), *apk != "", *staged)
	if err != nil {
		return err
	}
	if *raw != "" {
		out, err := b.guest(strings.Fields(*raw))
		fmt.Print(out)
		return err
	}
	argv := []string{"dbt", *iterations, *cold}
	identity["parameters"], identity["rounds"] = argv, *rounds
	if err := writeJSON(filepath.Join(t.report, "identity.json"), identity); err != nil {
		return err
	}
	var tables []string
	for round := range *rounds {
		sides := []string{"native", "guest"}
		if round%2 == 1 {
			slices.Reverse(sides)
		}
		records := map[string]string{}
		for _, side := range sides {
			lines, err := b.measure(side, argv)
			if err != nil {
				return err
			}
			path := filepath.Join(t.report, fmt.Sprintf("%s-%d.jsonl", side, round))
			if err := os.WriteFile(path, []byte(strings.Join(lines, "\n")+"\n"), 0o644); err != nil {
				return err
			}
			records[side] = path
			fmt.Fprintf(os.Stderr, "round %d %s done\n", round, side)
		}
		table, err := compareDBT(records["native"], records["guest"])
		if err != nil {
			return err
		}
		tables = append(tables, fmt.Sprintf("## round %d\n\n%s", round, table))
	}
	comparison := strings.Join(tables, "\n")
	fmt.Println(comparison)
	return os.WriteFile(filepath.Join(t.report, "comparison.txt"), []byte(comparison+"\n"), 0o644)
}

// buildELF builds the musl static benchmark; rust-lld links it, since the macOS cc cannot.
func (b *a64bench) buildELF() (string, error) {
	sysroot, err := exec.Command("rustc", "--print", "sysroot").Output()
	if err != nil {
		return "", fmt.Errorf("rustc --print sysroot: %w", err)
	}
	host, err := exec.Command("rustc", "--print", "host-tuple").Output()
	if err != nil {
		return "", fmt.Errorf("rustc --print host-tuple: %w", err)
	}
	linker := filepath.Join(strings.TrimSpace(string(sysroot)), "lib/rustlib", strings.TrimSpace(string(host)), "bin/rust-lld")
	manifest := filepath.Join(b.t.root, "tests/bench/a64bench/Cargo.toml")
	build := exec.Command("cargo", "build", "--locked", "--release", "--target", "aarch64-unknown-linux-musl", "--manifest-path", manifest)
	build.Env = append(os.Environ(), "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="+linker)
	build.Stdout, build.Stderr = os.Stderr, os.Stderr
	if err := run(build); err != nil {
		return "", err
	}
	return filepath.Join(b.t.root, "tests/bench/a64bench/target/aarch64-unknown-linux-musl/release/a64bench"), nil
}

func (b *a64bench) shell(argv ...string) (string, error) {
	out, err := b.d.output("shell", quote(argv))
	return strings.TrimSpace(out), err
}

func (b *a64bench) prepare(apk string, install, staged bool) (map[string]any, error) {
	app := func(argv ...string) error {
		_, err := b.shell(append([]string{"run-as", appPackage}, argv...)...)
		return err
	}
	if install {
		// Every given APK starts from empty data, so an A/B never reuses the other product's
		// persistent cache. Some ROMs refuse pm clear from the shell; a debug app may clear itself.
		if packages, _ := b.shell("pm", "list", "packages", appPackage); slices.Contains(strings.Fields(packages), "package:"+appPackage) {
			if err := app("pm", "clear", appPackage); err != nil {
				return nil, err
			}
		}
		if _, err := b.d.output("install", "-r", apk); err != nil {
			return nil, err
		}
		if _, err := b.shell("cmd", "package", "compile", "-m", "speed", "-f", appPackage); err != nil {
			return nil, err
		}
	}
	// Some ROMs refuse to start services of an app that has not been opened since installing.
	if _, err := b.shell("am", "start", "-W", "-n", appPackage+"/"+appPackage+".MainActivity"); err != nil {
		return nil, err
	}
	if err := b.d.push(b.elf, "a64bench"); err != nil {
		return nil, err
	}
	if !staged {
		for _, step := range [][]string{
			{"mkdir", "-p", a64benchRootfs + "/bin", a64benchRootfs + "/proc", a64benchRootfs + "/tmp", a64benchRootfs + "/dev"},
			{"cp", b.d.path("a64bench"), a64benchRootfs + "/bin/a64bench"},
			{"chmod", "755", a64benchRootfs + "/bin/a64bench"},
		} {
			if err := app(step...); err != nil {
				return nil, err
			}
		}
	}
	installed, err := (&upstreamRun{d: b.d}).installed(appPackage)
	if err != nil {
		return nil, err
	}
	elf, _ := fileDigest(b.elf)
	runsc, err := fileDigest(filepath.Join(b.t.root, "core/build/bin/runsc"))
	if err != nil {
		return nil, err
	}
	model, _ := b.shell("getprop", "ro.product.model")
	soc, _ := b.shell("getprop", "ro.soc.model")
	sdk, _ := b.shell("getprop", "ro.build.version.sdk")
	dump, _ := b.shell("dumpsys", "package", appPackage)
	return map[string]any{"device": b.t.serial, "model": model, "soc": soc, "sdk": sdk, "apk_sha256": installed,
		"debuggable": strings.Contains(dump, "DEBUGGABLE"), "rootfs_staged_earlier": staged,
		"elf_sha256": elf, "runsc_sha256": runsc}, nil
}

// guest runs a64bench in a container of the installed APK and returns its standard output.
func (b *a64bench) guest(argv []string) (string, error) {
	id := fmt.Sprintf("a64bench-%d", time.Now().UnixNano())
	bundle := filepath.Join(b.t.report, "bundles", id)
	config := map[string]any{"ociVersion": "1.0.2",
		"process": map[string]any{"args": append([]string{"/bin/a64bench"}, argv...), "env": []string{"TEST_TMPDIR=/tmp"}, "cwd": "/"},
		"root":    map[string]string{"path": "/data/user/0/" + appPackage + "/" + a64benchRootfs},
		"mounts": []map[string]string{{"destination": "/proc", "type": "proc"}, {"destination": "/tmp", "type": "tmpfs"},
			{"destination": "/dev", "type": "devtmpfs"}}}
	if err := writeJSON(filepath.Join(bundle, "config.json"), config); err != nil {
		return "", err
	}
	command := exec.Command(filepath.Join(b.t.root, "core/build/bin/runsc"), "--device", b.t.serial, "run", "--bundle", bundle, id)
	var stderr strings.Builder
	command.Stderr = &stderr
	out, err := command.Output()
	if err != nil {
		text := stderr.String()
		return string(out), fmt.Errorf("guest: %w: %s", err, text[max(0, len(text)-2000):])
	}
	return string(out), nil
}

func (b *a64bench) measure(side string, argv []string) ([]string, error) {
	var out string
	var err error
	if side == "native" {
		out, err = b.d.output("shell", quote(append([]string{b.d.path("a64bench")}, argv...)))
	} else {
		out, err = b.guest(argv)
	}
	if err != nil {
		return nil, err
	}
	var lines []string
	for _, line := range strings.Split(out, "\n") {
		if strings.HasPrefix(line, `{"suite":"dbt"`) {
			lines = append(lines, strings.TrimSpace(line))
		}
	}
	if len(lines) != len(a64benchKernels)*4 {
		return nil, fmt.Errorf("%s printed %d measurement records, expected %d", side, len(lines), len(a64benchKernels)*4)
	}
	return lines, nil
}

// runA64BenchCompare checks two JSONL files of the same ELF and prints the comparison table.
func runA64BenchCompare(t *tool, arguments []string) error {
	if len(arguments) != 2 {
		return fmt.Errorf("usage: %s NATIVE.jsonl GUEST.jsonl", t.name)
	}
	table, err := compareDBT(t.path(arguments[0]), t.path(arguments[1]))
	if err != nil {
		return fmt.Errorf("性能对账失败: %w", err)
	}
	fmt.Println(table)
	return nil
}

type dbtRecord struct {
	Pass, Iterations, NS int64
	Checksum             string
}

// readDBT reads the four passes of every kernel; lines that adb or the control plane add are
// not measurements.
func readDBT(path string) (map[string][4]dbtRecord, error) {
	file, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer file.Close()
	records := map[string][4]dbtRecord{}
	seen := map[string]bool{}
	scanner := bufio.NewScanner(file)
	for number := 1; scanner.Scan(); number++ {
		line := scanner.Text()
		decoder := json.NewDecoder(strings.NewReader(line))
		decoder.UseNumber()
		var raw map[string]any
		if err := decoder.Decode(&raw); err != nil {
			if strings.HasPrefix(strings.TrimSpace(line), `{"suite":"dbt"`) {
				return nil, fmt.Errorf("%s:%d: 测量 JSON 损坏", path, number)
			}
			continue
		}
		if raw["suite"] != "dbt" {
			continue
		}
		kernel, _ := raw["kernel"].(string)
		if !slices.Contains(a64benchKernels, kernel) {
			return nil, fmt.Errorf("%s:%d: 未知性能核 %v", path, number, raw["kernel"])
		}
		var record dbtRecord
		for field, target := range map[string]*int64{"pass": &record.Pass, "iterations": &record.Iterations, "ns": &record.NS} {
			value, ok := raw[field].(json.Number)
			parsed, err := value.Int64()
			if !ok || err != nil {
				return nil, fmt.Errorf("%s:%d: %s 不是整数", path, number, field)
			}
			*target = parsed
		}
		text, _ := raw["checksum"].(json.Number)
		checksum, ok := new(big.Int).SetString(string(text), 10)
		if !ok || checksum.Sign() < 0 || checksum.BitLen() > 64 {
			return nil, fmt.Errorf("%s:%d: 校验值超出 u64", path, number)
		}
		record.Checksum = checksum.String()
		if record.Pass < 1 || record.Pass > 4 || record.Iterations <= 0 || record.NS <= 0 {
			return nil, fmt.Errorf("%s:%d: 轮次、迭代数或计时非法", path, number)
		}
		key := fmt.Sprint(kernel, record.Pass)
		if seen[key] {
			return nil, fmt.Errorf("%s:%d: 重复测量 %s 第 %d 轮", path, number, kernel, record.Pass)
		}
		seen[key] = true
		passes := records[kernel]
		passes[record.Pass-1] = record
		records[kernel] = passes
	}
	if len(seen) != len(a64benchKernels)*4 {
		return nil, fmt.Errorf("%s: 只有 %d 条测量，需要 %d 条", path, len(seen), len(a64benchKernels)*4)
	}
	return records, scanner.Err()
}

// compareDBT summarizes the first pass and the median of passes 2-4 of every kernel; both
// sides must have run the same iterations and computed the same checksums.
func compareDBT(nativePath, guestPath string) (string, error) {
	native, err := readDBT(nativePath)
	if err != nil {
		return "", err
	}
	guest, err := readDBT(guestPath)
	if err != nil {
		return "", err
	}
	lines := []string{"| 核 | 迭代数 | 原生热态 ns/次 | 容器热态 ns/次 | 热态倍数 | 首轮倍数 |", "|---|---:|---:|---:|---:|---:|"}
	for _, kernel := range a64benchKernels {
		nativePasses, guestPasses := native[kernel], guest[kernel]
		all := append(nativePasses[:], guestPasses[:]...)
		for _, record := range all {
			if record.Iterations != all[0].Iterations {
				return "", fmt.Errorf("%s: 两侧轮次或迭代数不一致", kernel)
			}
			if record.Checksum != all[0].Checksum {
				return "", fmt.Errorf("%s: 校验值不一致，不能比较性能", kernel)
			}
		}
		warm := func(passes [4]dbtRecord) float64 {
			return median([]float64{float64(passes[1].NS), float64(passes[2].NS), float64(passes[3].NS)})
		}
		iterations := float64(all[0].Iterations)
		nativeNS, guestNS := warm(native[kernel]), warm(guest[kernel])
		lines = append(lines, fmt.Sprintf("| %s | %d | %.3f | %.3f | %.3fx | %.3fx |", kernel, all[0].Iterations,
			nativeNS/iterations, guestNS/iterations, guestNS/nativeNS,
			float64(guest[kernel][0].NS)/float64(native[kernel][0].NS)))
	}
	return strings.Join(lines, "\n"), nil
}
