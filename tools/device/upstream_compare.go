package main

import (
	"encoding/json"
	"flag"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"sort"
)

// minimumPass is the least number of declared upstream targets an accepted baseline passes.
const minimumPass = 229

// frozenRun is the part of freeze.json the comparison checks.
type frozenRun struct {
	ExecutionPolicy any                     `json:"execution_policy"`
	TargetPolicy    map[string]targetPolicy `json:"target_policy"`
	Jobs            int                     `json:"jobs"`
	GTestFilter     *string                 `json:"gtest_filter"`
	Kind            string                  `json:"kind"`
	Targets         []string                `json:"targets"`
	ELF             map[string]string       `json:"elf"`
	RootfsInputs    map[string]string       `json:"rootfs_inputs"`
	APK             string                  `json:"apk"`
	Device          string                  `json:"device"`
	Arch            string                  `json:"arch"`
	TestAPK         string                  `json:"test_apk"`
	CLI             string                  `json:"cli"`
}

// runUpstreamCompare checks a formal baseline against a reference run and the historical pass
// sets: no target, shard or GTest body that passed before may fail or go uncovered.
func runUpstreamCompare(t *tool, arguments []string) error {
	set := flag.NewFlagSet(t.name, flag.ExitOnError)
	reference := set.String("reference-run", "", "summary.json of the previous complete baseline (required)")
	passSets := set.String("pass-sets", "tests/upstream/reference/pass-sets.json", "historical target pass sets")
	set.Usage = func() {
		fmt.Fprintf(os.Stderr, "usage: %s -reference-run REFERENCE/summary.json SUMMARY.json\n", t.name)
		set.PrintDefaults()
	}
	if err := set.Parse(arguments); err != nil {
		return err
	}
	if *reference == "" || set.NArg() != 1 {
		set.Usage()
		return exitCode(2)
	}
	policy, err := loadUpstreamPolicy(filepath.Join(t.root, "3rdparty/gvisor"))
	if err != nil {
		return err
	}
	current, frozen, err := policy.loadRun(t.path(set.Arg(0)))
	if err != nil {
		fmt.Println("上游执行口径核验失败: " + err.Error())
		return exitCode(1)
	}
	previous, previousFrozen, err := policy.loadRun(t.path(*reference))
	if err == nil && (!reflect.DeepEqual(frozen.ELF, previousFrozen.ELF) || !reflect.DeepEqual(frozen.RootfsInputs, previousFrozen.RootfsInputs)) {
		err = fmt.Errorf("参考轮与本轮的原 ELF 或 rootfs 输入不同")
	}
	if err != nil {
		fmt.Println("上游执行口径核验失败: " + err.Error())
		return exitCode(1)
	}
	var sets map[string][]string
	data, err := os.ReadFile(t.path(*passSets))
	if err == nil {
		err = json.Unmarshal(data, &sets)
	}
	if err != nil {
		return err
	}
	if !compareRuns(policy, previous, current, sets, *reference) {
		return exitCode(1)
	}
	return nil
}

func (p *upstreamPolicy) loadRun(path string) ([]targetReport, frozenRun, error) {
	full, frozen, err := p.readVerifiedRun(path, "")
	if err != nil {
		return nil, frozen, err
	}
	recovered := 0
	for i, target := range full.Targets {
		if target.RC == 0 {
			continue
		}
		dir := filepath.Join(filepath.Dir(path), "single-runs", target.Target)
		if _, err := os.Stat(dir); os.IsNotExist(err) {
			continue
		} else if err != nil {
			return nil, frozen, err
		}
		single, inputs, err := p.readVerifiedRun(filepath.Join(dir, "summary.json"), target.Target)
		if err != nil {
			return nil, frozen, fmt.Errorf("single run %s: %w", dir, err)
		}
		if !frozen.sameTargetInputs(inputs, target.Target) {
			return nil, frozen, fmt.Errorf("single run %s differs in device, installation or target inputs", dir)
		}
		candidate := single.Targets[0]
		if candidate.RC == 0 {
			for k, shard := range candidate.Shards {
				if !slices.Equal(target.Shards[k].Expected, shard.Expected) {
					return nil, frozen, fmt.Errorf("single run %s: shard %d test membership changed", dir, k)
				}
			}
			full.Targets[i] = candidate
			recovered++
			fmt.Printf("%s：全量 rc=%d，完整单跑通过（%s）\n", target.Target, target.RC, dir)
		}
	}
	if recovered > 0 {
		fmt.Printf("原始全量 %d/%d，计入单跑后 %d/%d\n", full.Pass, full.Total, full.Pass+recovered, full.Total)
	}
	return full.Targets, frozen, nil
}

func (f frozenRun) sameTargetInputs(other frozenRun, target string) bool {
	if externalTargets[target] || !f.TargetPolicy[target].OneSandbox {
		if f.TestAPK == "" || f.TestAPK != other.TestAPK {
			return false
		}
	}
	return f.Device == other.Device && f.Arch == other.Arch && f.APK == other.APK && f.CLI == other.CLI && validDigest(f.CLI) &&
		f.ELF[target] != "" && f.ELF[target] == other.ELF[target] &&
		f.TargetPolicy[target] == other.TargetPolicy[target] && reflect.DeepEqual(f.RootfsInputs, other.RootfsInputs)
}

func (p *upstreamPolicy) readVerifiedRun(path, singleTarget string) (upstreamSummary, frozenRun, error) {
	var summary upstreamSummary
	var frozen frozenRun
	err := readJSON(path, &summary)
	if err == nil {
		err = readJSON(filepath.Join(filepath.Dir(path), "freeze.json"), &frozen)
	}
	if err == nil {
		err = p.verifyRun(filepath.Dir(path), summary, frozen, singleTarget)
	}
	return summary, frozen, err
}

// sameJSON compares two values by their JSON form.
func sameJSON(a, b any) bool {
	var x, y any
	for _, pair := range []struct {
		value  any
		target *any
	}{{a, &x}, {b, &y}} {
		encoded, err := json.Marshal(pair.value)
		if err != nil || json.Unmarshal(encoded, pair.target) != nil {
			return false
		}
	}
	return reflect.DeepEqual(x, y)
}

// verifyRun checks that a run used the fixed release policy unchanged, every original binary,
// complete shards under their own budgets, and one Kernel per case where upstream isolates.
func (p *upstreamPolicy) verifyRun(directory string, summary upstreamSummary, frozen frozenRun, singleTarget string) error {
	required := p.binaries
	if singleTarget != "" {
		required = []string{singleTarget}
	}
	switch {
	case !sameJSON(frozen.ExecutionPolicy, p.freeze()):
		return fmt.Errorf("execution policy is missing or differs from the fixed release")
	case singleTarget == "" && frozen.Jobs != 2:
		return fmt.Errorf("a full baseline requires Jobs2")
	case frozen.GTestFilter != nil || frozen.Kind != "upstream":
		return fmt.Errorf("acceptance requires unfiltered upstream binaries")
	case len(frozen.Targets) != len(required) || !sameSet(frozen.Targets, required) || len(frozen.ELF) != len(required):
		return fmt.Errorf("frozen binaries do not match the required target set")
	case !validDigest(frozen.CLI):
		return fmt.Errorf("freeze.json lacks a usable CLI fingerprint")
	case summary.APK != frozen.APK || summary.CLI != frozen.CLI:
		return fmt.Errorf("the results belong to another installation than freeze.json")
	}
	var names []string
	for _, report := range summary.Targets {
		names = append(names, report.Target)
	}
	if _, _, duplicates := coverage(frozen.Targets, names); len(duplicates) > 0 || !sameSet(names, frozen.Targets) {
		return fmt.Errorf("target coverage differs from freeze.json")
	}
	for _, report := range summary.Targets {
		if err := p.verifyTarget(directory, report, frozen.TargetPolicy[report.Target]); err != nil {
			return fmt.Errorf("%s: %w", report.Target, err)
		}
	}
	return nil
}

func (p *upstreamPolicy) verifyTarget(directory string, report targetReport, policy targetPolicy) error {
	if declared, ok := p.targets[report.Target]; ok && policy != declared {
		return fmt.Errorf("upstream policy was overridden")
	} else if !ok && (policy.BudgetSource != "supplemental-explicit" || policy.TimeoutSeconds <= 0) {
		return fmt.Errorf("missing explicit supplemental diagnostic budget")
	}
	if report.Policy != policy {
		return fmt.Errorf("result policy differs from the frozen input")
	}
	var plan upstreamPlan
	data, err := os.ReadFile(filepath.Join(directory, "logs", report.Target, "plan.json"))
	if err == nil {
		err = json.Unmarshal(data, &plan)
	}
	if err != nil {
		return err
	}
	resolved := planShards(report.Target, policy, plan.Discovered, "")
	if !sameJSON(plan.Shards, resolved.Shards) || plan.DiscoverySHA256 != resolved.DiscoverySHA256 {
		return fmt.Errorf("shard membership differs from the upstream discovery indices")
	}
	if len(report.Shards) != policy.ShardCount {
		return fmt.Errorf("missing or duplicated shard")
	}
	for i, shard := range report.Shards {
		if err := verifyShard(shard, resolved.Shards[i], policy); err != nil {
			return fmt.Errorf("shard %d: %w", i, err)
		}
		if report.RC == 0 && shard.RC != 0 {
			return fmt.Errorf("passing target contains failed shard %d", i)
		}
	}
	if report.RC == 0 && len(report.Failed) > 0 {
		return fmt.Errorf("passing target hides a failed GTest case")
	}
	return nil
}

func verifyShard(shard shardReport, planned plannedShard, policy targetPolicy) error {
	interval := shard.Deadline - shard.Started
	if shard.StartedNs != 0 || shard.DeadlineNs != 0 {
		interval = float64(shard.DeadlineNs-shard.StartedNs) / 1e9
	}
	switch {
	case shard.Index != planned.Index:
		return fmt.Errorf("shards are out of order")
	case shard.TimeoutSeconds != policy.TimeoutSeconds || !slices.Equal(shard.Expected, planned.Cases):
		return fmt.Errorf("budget or membership changed")
	case math.Abs(interval-float64(policy.TimeoutSeconds)) > 1e-6:
		return fmt.Errorf("actual deadline %.6fs differs from the upstream budget", interval)
	case shard.RC != 0:
		return nil
	}
	if _, _, duplicates := coverage(planned.Cases, shard.Completed); !sameSet(shard.Completed, planned.Cases) ||
		len(duplicates) > 0 || len(shard.Failed) > 0 || len(shard.Errors) > 0 || shard.ElapsedSeconds > interval {
		return fmt.Errorf("passing shard lacks complete, in-budget coverage")
	}
	if !policy.OneSandbox {
		identities := map[string]bool{}
		for _, run := range shard.Runs {
			identities[run.ContainerID] = true
		}
		if len(shard.Runs) != len(planned.Cases) || len(identities) != len(planned.Cases) {
			return fmt.Errorf("isolated cases reused a Kernel")
		}
	} else if len(planned.Cases) > 0 && (len(shard.Runs) != 1 || !slices.Equal(shard.Runs[0].Cases, planned.Cases)) {
		return fmt.Errorf("one-sandbox shard was split across invocations")
	}
	return nil
}

// layer is one level of the comparison: what passed before, what passes now, and what the
// current run covers at all.
type layer struct {
	name                      string
	reference, current, cover map[string]bool
}

func compareRuns(policy *upstreamPolicy, previous, current []targetReport, sets map[string][]string, reference string) bool {
	passed, ran := map[string]bool{}, map[string]bool{}
	for _, report := range current {
		ran[report.Target] = true
		passed[report.Target] = report.RC == 0
	}
	formal, declared, supplemental, extra := 0, 0, 0, 0
	for target := range ran {
		if _, ok := policy.targets[target]; ok {
			declared++
			if passed[target] {
				formal++
			}
		} else {
			extra++
			if passed[target] {
				supplemental++
			}
		}
	}
	accepted := formal >= minimumPass
	fmt.Printf("上游声明目标通过 %d/%d（下限 %d）\n补充诊断通过 %d/%d\n", formal, declared, minimumPass, supplemental, extra)
	names := make([]string, 0, len(sets))
	for name := range sets {
		names = append(names, name)
	}
	sort.Strings(names)
	for _, name := range names {
		var missing, regressed []string
		for _, target := range sets[name] {
			switch {
			case !ran[target]:
				missing = append(missing, target)
			case !passed[target]:
				regressed = append(regressed, target)
			}
		}
		verdict := "零回退"
		if len(missing)+len(regressed) > 0 {
			verdict, accepted = "不通过", false
		}
		fmt.Printf("%s（%d 项）：%s\n", name, len(sets[name]), verdict)
		printKeys("回退", regressed, len(regressed))
		printKeys("未运行", missing, len(missing))
	}
	fmt.Println("逐层参考：" + reference)
	for _, l := range layers(previous, current) {
		accepted = l.print() && accepted
	}
	var failed []string
	for target := range ran {
		if !passed[target] {
			failed = append(failed, target)
		}
	}
	sort.Strings(failed)
	if len(failed) > 0 {
		fmt.Printf("验收未通过：%v\n", failed)
	}
	if accepted {
		fmt.Println("结论：通过")
	} else {
		fmt.Println("结论：不通过")
	}
	return accepted
}

// layers compares targets, shards and GTest bodies. A body passes when it completed without
// failing, so the bodies that passed inside a failed reference target stay protected.
func layers(previous, current []targetReport) []layer {
	result := make([]layer, 3)
	for i, name := range []string{"target", "shard", "body"} {
		result[i] = layer{name: name, reference: map[string]bool{}, current: map[string]bool{}, cover: map[string]bool{}}
	}
	for _, side := range []struct {
		reports []targetReport
		now     bool
	}{{previous, false}, {current, true}} {
		add := func(l *layer, key string, pass bool) {
			passes := l.reference
			if side.now {
				l.cover[key] = true
				passes = l.current
			}
			if pass {
				passes[key] = true
			}
		}
		for _, report := range side.reports {
			add(&result[0], report.Target, report.RC == 0)
			for _, shard := range report.Shards {
				add(&result[1], fmt.Sprintf("%s#shard%d", report.Target, shard.Index), shard.RC == 0)
			}
			for _, name := range report.Expected {
				pass := slices.Contains(report.Completed, name) && !slices.Contains(report.Failed, name)
				add(&result[2], report.Target+"::"+name, pass)
			}
		}
	}
	return result
}

func (l layer) print() bool {
	var regressed, missing, added []string
	for key := range l.reference {
		switch {
		case !l.cover[key]:
			missing = append(missing, key)
		case !l.current[key]:
			regressed = append(regressed, key)
		}
	}
	for key := range l.current {
		if !l.reference[key] {
			added = append(added, key)
		}
	}
	sort.Strings(regressed)
	sort.Strings(missing)
	verdict := "零回退"
	if len(regressed)+len(missing) > 0 {
		verdict = "不通过"
	}
	fmt.Printf("%s：参考通过 %d，本轮通过 %d，新增通过 %d；%s\n", l.name, len(l.reference), len(l.current), len(added), verdict)
	printKeys("回退", regressed, len(regressed))
	printKeys("覆盖缺失", missing, len(missing))
	return len(regressed)+len(missing) == 0
}

func printKeys(title string, keys []string, total int) {
	const shown = 20
	for _, key := range keys[:min(len(keys), shown)] {
		fmt.Printf("  %s %s\n", title, key)
	}
	if total > shown {
		fmt.Printf("  %s另有 %d 项\n", title, total-shown)
	}
}
