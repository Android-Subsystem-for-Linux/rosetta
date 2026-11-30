package main

import (
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"sort"
	"strings"
)

// run alternates the order of CPUs and sides by repetition, requires every side to compute
// the same checksums, and summarizes the medians of pass 1 and later.
func (b *box64Bench) run(apk string) error {
	var records []map[string]any
	checksums := map[string]any{}
	for repetition := range b.repetitions {
		cpus, sides := slices.Clone(b.cpus), slices.Clone(b.sides)
		if repetition%2 == 1 {
			slices.Reverse(cpus)
			slices.Reverse(sides)
		}
		for _, cpu := range cpus {
			for _, mode := range b.modes {
				for _, side := range sides {
					rows, err := b.measure(side, mode, cpu, repetition)
					if err != nil {
						return err
					}
					for _, row := range rows {
						key := fmt.Sprint(mode, row["kernel"], row["pass"])
						if previous, ok := checksums[key]; ok && previous != row["checksum"] {
							return fmt.Errorf("checksum mismatch for %s", key)
						}
						checksums[key] = row["checksum"]
						row["side"], row["cpu"], row["repetition"] = side, cpu, repetition
						records = append(records, row)
					}
					if err := writeJSON(filepath.Join(b.t.report, "records.json"), records); err != nil {
						return err
					}
				}
			}
		}
	}
	if err := writeJSON(filepath.Join(b.t.report, "summary.json"), b.summarize(records)); err != nil {
		return err
	}
	if b.nativeOnly {
		return nil
	}
	argv := runscArgv(b.cli, b.t.serial, "list")
	remaining, err := exec.Command(argv[0], argv[1:]...).Output()
	if err != nil {
		return fmt.Errorf("runsc list: %w", err)
	}
	if err := os.WriteFile(filepath.Join(b.t.report, "containers-after.txt"), remaining, 0o644); err != nil {
		return err
	}
	if strings.Contains(string(remaining), "box64bench-") {
		return fmt.Errorf("benchmark containers remain")
	}
	if installed, err := (&upstreamRun{d: b.d}).installed(appPackage); err != nil || installed != apk {
		return fmt.Errorf("the installed APK changed during the measurement: %v", err)
	}
	return nil
}

func (b *box64Bench) summarize(records []map[string]any) []map[string]any {
	type group struct {
		cpu           int
		suite, kernel string
	}
	groups := map[group]bool{}
	for _, row := range records {
		groups[group{row["cpu"].(int), row["suite"].(string), row["kernel"].(string)}] = true
	}
	keys := make([]group, 0, len(groups))
	for key := range groups {
		keys = append(keys, key)
	}
	sort.Slice(keys, func(i, j int) bool {
		a, c := keys[i], keys[j]
		return a.cpu < c.cpu || a.cpu == c.cpu && (a.suite < c.suite || a.suite == c.suite && a.kernel < c.kernel)
	})
	var summary []map[string]any
	for _, key := range keys {
		item := map[string]any{"cpu": key.cpu, "suite": key.suite, "kernel": key.kernel}
		medians := map[string]float64{}
		for _, side := range b.sides {
			var ns, cpuNs, perOperation []float64
			for _, row := range records {
				if row["cpu"].(int) == key.cpu && row["suite"] == key.suite && row["kernel"] == key.kernel &&
					row["side"] == side && number(row["pass"]) >= 1 {
					ns = append(ns, number(row["ns"]))
					cpuNs = append(cpuNs, number(row["cpu_ns"]))
					perOperation = append(perOperation, number(row["ns"])/number(row["operations"]))
				}
			}
			medians[side] = median(ns)
			item[side] = map[string]any{"ns": medians[side], "cpu_ns": median(cpuNs),
				"ns_per_operation": median(perOperation), "range_ns": []float64{slices.Min(ns), slices.Max(ns)}}
		}
		item["native_box64_over_native_a64"] = medians["native-box64"] / medians["native-a64"]
		if !b.nativeOnly {
			item["x64_over_native_a64"] = medians["guest-x64"] / medians["native-a64"]
			item["x64_over_native_box64"] = medians["guest-x64"] / medians["native-box64"]
		}
		summary = append(summary, item)
	}
	return summary
}

func number(value any) float64 {
	result, _ := value.(json.Number).Float64()
	return result
}

func median(values []float64) float64 {
	sorted := slices.Sorted(slices.Values(values))
	if len(sorted) == 0 {
		return 0
	}
	if middle := len(sorted) / 2; len(sorted)%2 == 1 {
		return sorted[middle]
	} else {
		return (sorted[middle-1] + sorted[middle]) / 2
	}
}
