package main

import (
	"archive/tar"
	"bytes"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/tools/device/adb"
)

// fixtures runs the targets that need host fixtures in the app's SELinux domain or a fresh
// Kernel per case, all in one instrumentation of the test APK: AMS kills the package whenever
// an instrumentation starts or ends, so none may run between CLI targets.
func (r *upstreamRun) fixtures(targets []string, plans map[string]upstreamPlan) ([]targetReport, error) {
	if _, err := r.d.runAs("mkdir", "-p", "files/upstream-inputs"); err != nil {
		return nil, err
	}
	var external, isolated []string
	budget := 120 * time.Second
	for _, target := range targets {
		local := filepath.Join(r.t.report, "fixture-"+target+".json")
		if err := writeJSON(local, map[string]any{"spec": r.baseSpec(target), "execution": plans[target]}); err != nil {
			return nil, err
		}
		name := "fixture-" + target + ".json"
		if _, err := r.d.Output("push", local, r.d.path(name)); err != nil {
			return nil, err
		}
		if _, err := r.d.runAs("cp", r.d.path(name), "files/upstream-inputs/"+target+".json"); err != nil {
			return nil, err
		}
		if externalTargets[target] {
			external = append(external, target)
		} else {
			isolated = append(isolated, target)
		}
		policy := r.policies[target]
		budget += time.Duration(policy.TimeoutSeconds*policy.ShardCount) * time.Second
	}
	if _, err := r.d.runAs("rm", "-rf", "files/upstream-fixtures"); err != nil {
		return nil, err
	}
	var classes []string
	arguments := []string{"am", "instrument", "-w", "-r"}
	if len(external) > 0 {
		classes = append(classes, appPackage+".UpstreamHostFixtureTest#externalFixtures")
		arguments = append(arguments, "-e", "targets", strings.Join(external, ","))
	}
	if len(isolated) > 0 {
		classes = append(classes, appPackage+".UpstreamKernelIsolationTest#isolatedTargets")
		arguments = append(arguments, "-e", "isolatedTargets", strings.Join(isolated, ","))
	}
	arguments = append(arguments, "-e", "class", strings.Join(classes, ","), "-e", "jobs", fmt.Sprint(r.jobs))
	if r.filter != "" {
		arguments = append(arguments, "-e", "gtestFilter", r.filter)
	}
	arguments = append(arguments, testPackage+"/androidx.test.runner.AndroidJUnitRunner")
	failure := r.instrument(arguments, budget)
	if err := r.retrieveFixtures(targets); err != nil {
		return nil, err
	}
	var reports []targetReport
	for _, target := range targets {
		reports = append(reports, r.record(r.fixtureReport(target, plans[target], failure)))
	}
	return reports, nil
}

// instrument runs the instrumentation and returns why it failed to finish, if it did.
func (r *upstreamRun) instrument(arguments []string, budget time.Duration) string {
	log, err := os.Create(filepath.Join(r.t.report, "fixtures-instrumentation.log"))
	if err != nil {
		return err.Error()
	}
	defer func() { _ = log.Close() }()
	command := r.d.Command("shell", adb.Quote(arguments))
	command.Stdout, command.Stderr = log, log
	if err := command.Start(); err != nil {
		return err.Error()
	}
	if _, timedOut := waitUntil(command, time.Now().Add(budget)); timedOut {
		return fmt.Sprintf("instrumentation exceeded %s", budget)
	}
	return ""
}

// retrieveFixtures copies the reports and logs the test APK wrote under files/upstream-fixtures.
func (r *upstreamRun) retrieveFixtures(targets []string) error {
	var archive bytes.Buffer
	command := r.d.Command("exec-out", "run-as", appPackage, "tar", "-C", "files", "-cf", "-", "upstream-fixtures")
	command.Stdout = &archive
	_ = command.Run() // a missing directory leaves the reports missing, which fails the targets
	if err := os.WriteFile(filepath.Join(r.t.report, "fixtures.tar"), archive.Bytes(), 0o644); err != nil {
		return err
	}
	reader := tar.NewReader(&archive)
	for {
		header, err := reader.Next()
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			// Truncated/missing tar leaves fixture reports missing, which fails the targets cleanly.
			return nil //nolint:nilerr // missing fixture tar is handled downstream by missing result.json
		}
		parts := strings.Split(filepath.Clean(header.Name), "/")
		if header.Typeflag != tar.TypeReg || len(parts) < 3 || parts[0] != "upstream-fixtures" ||
			!slices.Contains(targets, parts[1]) || slices.Contains(parts, "..") {
			continue
		}
		destination := filepath.Join(append([]string{r.t.report, "logs"}, parts[1:]...)...)
		if err := os.MkdirAll(filepath.Dir(destination), 0o755); err != nil {
			return err
		}
		data, err := io.ReadAll(reader)
		if err != nil {
			return err
		}
		if err := os.WriteFile(destination, data, 0o644); err != nil {
			return err
		}
	}
}

// fixtureReport checks the report of a fixture target: complete coverage and, for isolated
// targets, one distinct Kernel per case within the Jobs limit.
func (r *upstreamRun) fixtureReport(target string, plan upstreamPlan, failure string) targetReport {
	missing := targetReport{Target: target, RC: 1, Policy: plan.Policy, Error: failure, Shards: []shardReport{},
		Expected: []string{}, Completed: []string{}, Failed: []string{}, Runs: []runReport{}}
	if missing.Error == "" {
		missing.Error = "missing instrumentation target result"
	}
	var report targetReport
	if err := readJSON(filepath.Join(r.t.report, "logs", target, "result.json"), &report); err != nil {
		if !os.IsNotExist(err) {
			missing.Error = err.Error()
		}
		return missing
	}
	if plan.EmptyCompiled {
		if len(report.Expected) != 0 || !sameSet(report.Expected, report.Completed) {
			report.RC = max(report.RC, 1)
		}
		report.EmptyCompiled = &plan.EmptyCompiled
		return report
	}
	if len(report.Expected) == 0 || !sameSet(report.Expected, report.Completed) {
		report.RC = max(report.RC, 1)
	}
	if !r.policies[target].OneSandbox {
		independent := len(report.Runs) == len(report.Expected)
		identities := map[string]bool{}
		for _, run := range report.Runs {
			independent = independent && run.ContainerID != "" && !identities[run.ContainerID]
			identities[run.ContainerID] = true
		}
		peak := report.PeakActiveKernels
		bounded := report.Jobs == r.jobs && peak != nil && *peak > 0 && *peak <= r.jobs
		if !independent || !bounded {
			report.RC = max(report.RC, 1)
			report.Errors = append(report.Errors, "independent Kernel or Jobs limit evidence missing")
		}
	}
	return report
}

func sameSet(a, b []string) bool {
	missing, unexpected, _ := coverage(a, b)
	return len(missing) == 0 && len(unexpected) == 0
}
