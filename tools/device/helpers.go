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
	"slices"
	"sort"
	"strings"
	"sync"
)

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

func sortedMapKeys[V any](m map[string]V) []string {
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	return keys
}

func median(values []float64) float64 {
	sorted := slices.Sorted(slices.Values(values))
	if len(sorted) == 0 {
		return 0
	}
	if mid := len(sorted) / 2; len(sorted)%2 == 1 {
		return sorted[mid]
	}
	return (sorted[len(sorted)/2-1] + sorted[len(sorted)/2]) / 2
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

func validDigest(value string) bool {
	if len(value) != 64 {
		return false
	}
	_, err := hex.DecodeString(value)
	return err == nil
}

func (t *tool) recordDigests(paths ...string) error {
	var lines strings.Builder
	for _, p := range paths {
		sum, err := fileDigest(p)
		if err != nil {
			return err
		}
		fmt.Fprintf(&lines, "%s  %s\n", sum, p)
	}
	return os.WriteFile(filepath.Join(t.report, "binaries.sha256"), []byte(lines.String()), 0o644)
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

func gitHead(root string) string {
	out, _ := exec.Command("git", "-C", root, "rev-parse", "HEAD").Output()
	return strings.TrimSpace(string(out))
}

type deviceMeta struct {
	Serial, Model, Hardware, SoC, SDK, BuildFP, GitCommit, APKSHA256 string
	Debuggable                                                       bool
}

func (t *tool) collectDeviceMeta(d *device, pkg string, requireAPK bool) (deviceMeta, error) {
	m := deviceMeta{
		Serial: t.serial, Model: d.GetProp("ro.product.model"), Hardware: d.GetProp("ro.hardware"),
		SoC: d.GetProp("ro.soc.model"), SDK: d.GetProp("ro.build.version.sdk"),
		BuildFP: d.GetProp("ro.build.fingerprint"), GitCommit: gitHead(t.root),
	}
	if pkg != "" {
		installed, err := d.InstalledSHA256(pkg)
		if err != nil && requireAPK {
			return m, err
		}
		m.APKSHA256 = installed
		dump, _ := d.Shell("dumpsys", "package", pkg)
		m.Debuggable = strings.Contains(dump, "DEBUGGABLE")
	}
	return m, nil
}

func (m deviceMeta) gfxIdentity() map[string]any {
	return map[string]any{
		"device": m.Serial, "model": m.Model, "soc": m.SoC, "sdk": m.SDK,
		"git_commit": m.GitCommit, "apk_sha256": m.APKSHA256, "debuggable": m.Debuggable,
	}
}

// runBenchmarkRounds runs rounds over items and sides, reversing side order on odd rounds.
func runBenchmarkRounds(rounds int, items, sides []string, fn func(round int, item, side string) error, onRoundEnd func(round int) error) error {
	if len(items) == 0 {
		items = []string{""}
	}
	for round := range rounds {
		order := slices.Clone(sides)
		if round%2 == 1 {
			slices.Reverse(order)
		}
		for _, item := range items {
			for _, side := range order {
				if err := fn(round, item, side); err != nil {
					return err
				}
			}
		}
		if onRoundEnd != nil {
			if err := onRoundEnd(round); err != nil {
				return err
			}
		}
	}
	return nil
}

type pushFile struct{ remote, local string }

type nativeRunSpec struct {
	files               []pushFile
	libConfig           string
	androidLibs, env    []string
	buildCmd            func(d *device) []string
	emission, mkdirEmit bool
	warnEmitErr         bool
}

func (t *tool) pushAndRunNative(spec nativeRunSpec) error {
	digestPaths := make([]string, len(spec.files))
	for i, f := range spec.files {
		digestPaths[i] = f.local
	}
	if err := t.recordDigests(digestPaths...); err != nil {
		return err
	}
	d, err := t.open()
	if err != nil {
		return err
	}
	defer d.close()
	for _, f := range spec.files {
		if err := d.push(f.local, f.remote); err != nil {
			return err
		}
	}
	if len(spec.androidLibs) > 0 {
		if err := t.pushAndroidLibs(d, spec.libConfig, spec.androidLibs...); err != nil {
			return err
		}
	}
	argv := []string{"env", "LD_LIBRARY_PATH=" + d.dir}
	if spec.emission {
		argv = append(argv, "SHIM_EMIT_DIR="+d.path("emission"))
		if spec.mkdirEmit {
			if _, err := d.Output("shell", "mkdir", d.path("emission")); err != nil {
				return err
			}
		}
	}
	argv = append(argv, spec.env...)
	argv = append(argv, t.taskset(spec.buildCmd(d))...)
	code, err := d.RunLogged(argv, filepath.Join(t.report, "device.log"))
	if err != nil {
		return err
	}
	if spec.emission {
		if err := t.retrieveEmission(d, true); err != nil {
			if spec.warnEmitErr && code != 0 {
				fmt.Fprintf(os.Stderr, "warning: retrieve emission after failure (exit %d): %v\n", code, err)
				return status(code)
			}
			return err
		}
	}
	return status(code)
}
