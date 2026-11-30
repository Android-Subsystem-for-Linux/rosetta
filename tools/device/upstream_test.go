package main

import (
	"encoding/json"
	"slices"
	"strings"
	"testing"
)

func TestFixtureReportPreservesAndroidJSON(t *testing.T) {
	fixture := json.RawMessage(`{
		"target":"pipe_external_test","rc":0,"elapsed_seconds":1,"jobs":2,"peak_active_kernels":1,
		"policy":{"label":"pipe_external_test","declaration":"BUILD","size":"medium","timeout":"moderate",
			"timeout_explicit":false,"timeout_seconds":300,"shard_count":1,"one_sandbox":false,"budget_source":"upstream"},
		"expected":["Pipe.Read"],"completed":["Pipe.Read"],"failed":[],"missing":[],"unexpected":[],
		"duplicates":[],"errors":[],"shards":[],"runs":[{"label":"read","rc":0,"started":["Pipe.Read"],
			"completed":["Pipe.Read"],"failed":[],"exit_completed":[],"cases":["Pipe.Read"],"timings_seconds":{}}]
	}`)
	var report targetReport
	if err := json.Unmarshal(fixture, &report); err != nil {
		t.Fatal(err)
	}
	if !sameJSON(report, fixture) {
		t.Fatalf("fixture fields changed in the host report: %+v", report)
	}
}

func TestDiagnosticBudgetKeepsItsFrozenFields(t *testing.T) {
	for _, frozen := range []json.RawMessage{
		[]byte(`{"timeout_seconds":900,"shard_count":1,"one_sandbox":true,"budget_source":"supplemental-explicit","label":null,"declaration":null,"size":null,"timeout":null}`),
		[]byte(`{"timeout_seconds":300,"shard_count":1,"one_sandbox":true,"budget_source":"standalone-probe"}`),
	} {
		var policy targetPolicy
		if err := json.Unmarshal(frozen, &policy); err != nil {
			t.Fatal(err)
		}
		if !sameJSON(policy, frozen) {
			t.Errorf("diagnostic budget changed on round trip: %s", frozen)
		}
	}
}

func TestGTestResultJudgesOnlyCompletedCases(t *testing.T) {
	for _, c := range []struct {
		name, output      string
		rc                int
		completed, failed []string
		exitCompleted     []string
	}{
		{"exit 0 cannot hide a failed case", "[ RUN      ] S.A\n[  FAILED  ] S.A (1 ms)\n", 0, []string{"S.A"}, []string{"S.A"}, nil},
		{"an assertion before exit 0 leaves the case incomplete", "[ RUN      ] S.A\nx.cc:3: Failure\n", 0, []string{}, []string{}, nil},
		{"a successful exit from the last case completes it",
			"[ RUN      ] S.A\n[       OK ] S.A (1 ms)\n[ RUN      ] S.B\n", 0, []string{"S.A", "S.B"}, []string{}, []string{"S.B"}},
		{"a skipped case is completed", "[ RUN      ] S.A\n[  SKIPPED ] S.A (0 ms)\n", 0, []string{"S.A"}, []string{}, nil},
	} {
		report := runReport{RC: c.rc}
		gtestResult(&report, c.output)
		if !slices.Equal(report.Completed, c.completed) || !slices.Equal(report.Failed, c.failed) ||
			!slices.Equal(report.ExitCompleted, c.exitCompleted) {
			t.Errorf("%s: completed %v failed %v exit %v", c.name, report.Completed, report.Failed, report.ExitCompleted)
		}
	}
}

func TestDisabledCasesKeepTheirShardIndex(t *testing.T) {
	plan := planShards("t", targetPolicy{ShardCount: 2}, []string{"S.A", "S.DISABLED_B", "S.C", "S.D"}, "")
	if !slices.Equal(plan.Shards[0].Cases, []string{"S.A", "S.C"}) || !slices.Equal(plan.Shards[1].Selected, []string{"S.DISABLED_B", "S.D"}) ||
		!slices.Equal(plan.Shards[1].Cases, []string{"S.D"}) {
		t.Errorf("shards %+v", plan.Shards)
	}
}

func TestComparisonProtectsBodiesOfFailedTargets(t *testing.T) {
	summary := func(rc int, completed, failed []string, expected ...string) []targetReport {
		return []targetReport{{Target: "t", RC: rc, Expected: expected, Completed: completed,
			Failed: failed, Shards: []shardReport{{RC: rc}}}}
	}
	reference := summary(1, []string{"S.A", "S.B"}, []string{"S.B"}, "S.A", "S.B", "S.C")
	current := summary(1, []string{"S.A", "S.B"}, []string{"S.A"}, "S.A", "S.B")
	bodies := layers(reference, current)[2]
	if bodies.print() || !bodies.reference["t::S.A"] || bodies.current["t::S.A"] || !bodies.current["t::S.B"] {
		t.Errorf("body layer %+v", bodies)
	}
	if again := layers(reference, reference)[2]; !again.print() {
		t.Errorf("an identical run must not regress")
	}
}

func TestSingleTargetRunUsesTheSameArtifacts(t *testing.T) {
	full := frozenRun{
		Device: "phone", Arch: "arm64", APK: "app", TestAPK: "instrumentation", CLI: strings.Repeat("a", 64),
		ELF:          map[string]string{"ordinary": "one", "fixture": "two"},
		TargetPolicy: map[string]targetPolicy{"ordinary": {OneSandbox: true}, "fixture": {OneSandbox: false}},
	}
	single := full
	single.TestAPK = "" // A CLI-only run does not load the instrumentation APK.
	if !full.sameTargetInputs(single, "ordinary") || full.sameTargetInputs(single, "fixture") {
		t.Fatal("single-target evidence should match the APKs actually used")
	}
	single.APK = "different"
	if full.sameTargetInputs(single, "ordinary") {
		t.Fatal("accepted a single run from another product APK")
	}
}

// The runsc-era reports have no cli fingerprint; an empty string used to compare equal.
func TestReportsWithoutCLIFingerprintAreRejected(t *testing.T) {
	full := frozenRun{
		Device: "phone", Arch: "arm64", APK: "app", CLI: strings.Repeat("a", 64),
		ELF:          map[string]string{"ordinary": "one"},
		TargetPolicy: map[string]targetPolicy{"ordinary": {OneSandbox: true}},
	}
	old := full
	old.CLI = ""
	if full.sameTargetInputs(old, "ordinary") {
		t.Fatal("a report without a cli fingerprint was accepted")
	}
	if !full.sameTargetInputs(full, "ordinary") {
		t.Fatal("identical inputs were rejected")
	}
}
