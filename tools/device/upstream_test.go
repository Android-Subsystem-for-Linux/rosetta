package main

import (
	"slices"
	"testing"
)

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
	summary := func(rc int, completed, failed []string, expected ...string) upstreamSummary {
		return upstreamSummary{Targets: []targetReport{{Target: "t", RC: rc, Expected: expected, Completed: completed,
			Failed: failed, Shards: []shardReport{{RC: rc}}}}}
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
