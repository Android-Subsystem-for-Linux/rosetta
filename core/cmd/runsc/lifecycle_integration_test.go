package main

import (
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"

	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestAndroidLifecycle(t *testing.T) {
	f := newAndroidFixture(t)
	t.Run("create_start_wait_delete", f.splitLifecycle)
	t.Run("detach_survives_cli_exit", f.detachedLifecycle)
	t.Run("detach_survives_supervisor_death", f.detachedSupervisorDeath)
	t.Run("short_init_retains_exit", f.detachedExit)
	t.Run("launch_failure_ownership", f.lifecycleFailure)
	if reverse := f.adb(t, "reverse", "--list"); strings.TrimSpace(reverse) != "" {
		t.Fatalf("reverse mapping leaked: %s", reverse)
	}
}

func (f *androidFixture) splitLifecycle(t *testing.T) {
	command := f.command(t, []string{"sleep", "60"})
	command.Args[slices.Index(command.Args, "run")] = "create"
	id := command.Args[len(command.Args)-1]
	bundle := command.Args[len(command.Args)-2]
	f.cleanupContainer(t, id)
	startCLI(t, command).success(t)
	created := f.checkState(t, id, specs.StateCreated, 0)
	f.checkCreatedSnapshot(t, created, bundle)
	duplicate := exec.CommandContext(t.Context(), f.binary, command.Args[1:]...)
	if output, err := duplicate.CombinedOutput(); err == nil {
		t.Fatalf("duplicate create succeeded: %s", output)
	}
	if err := os.Remove(filepath.Join(bundle, "config.json")); err != nil {
		t.Fatal(err)
	}
	f.checkState(t, id, specs.StateCreated, 0)
	f.controlOutput(t, "start", id)
	f.controlOutput(t, "pause", id)
	paused := f.checkState(t, id, specs.StateRunning, 0)
	if !paused.Paused || paused.Pid != created.Pid || paused.Bundle != bundle || paused.Annotations[fixtureAnnotation] != fixtureAnnotationValue {
		t.Fatalf("pause changed state identity or saved metadata: %+v", paused)
	}
	f.controlOutput(t, "resume", id)
	if output, err := exec.CommandContext(t.Context(), f.binary, "--device", f.bridge.serial, "start", id).CombinedOutput(); err == nil {
		t.Fatalf("repeated start succeeded: %s", output)
	}
	if output := f.controlOutput(t, "exec", id, "/bin/busybox", "echo", "still-running"); output != "still-running\n" {
		t.Fatalf("repeated start damaged the container: %q", output)
	}
	f.controlOutput(t, "kill", id, "TERM")
	f.startWait(t, id, false).result(t, id, 143)
	f.startWait(t, id, false).result(t, id, 143)
	if state := f.checkState(t, id, specs.StateStopped, 143); state.Pid != 0 || state.Paused {
		t.Fatalf("stopped state still reports the running Sentry: %+v", state)
	}
	f.controlOutput(t, "delete", id)
	f.waitAbsent(t, id)
}

func (f *androidFixture) detachedLifecycle(t *testing.T) {
	// Reading must see EOF, and output larger than a pipe must not
	// depend on the CLI surviving. The marker is then read through normal exec.
	script := "if read ignored; then exit 71; fi; " +
		"printf ready > /tmp/lifecycle-ready; " +
		"while [ ! -f /tmp/lifecycle-continue ]; do /bin/busybox sleep 0.05; done; " +
		"/bin/busybox dd if=/dev/zero bs=65536 count=4; " +
		"/bin/busybox head -c 262144 /dev/zero >&2; " +
		"printf discarded-error >&2; printf done > /tmp/lifecycle-done; " +
		"exec /bin/busybox sleep 60"
	command := f.command(t, []string{"sh", "-c", script})
	command.Args = slices.Insert(command.Args, len(command.Args)-1, "--detach")
	command.Stdin = strings.NewReader("must-not-reach-guest\n")
	id := command.Args[len(command.Args)-1]
	f.cleanupContainer(t, id)
	startCLI(t, command).success(t)
	f.checkState(t, id, specs.StateRunning, 0)
	readMarker := "while [ ! -f /tmp/lifecycle-ready ]; do /bin/busybox sleep 0.05; done; /bin/busybox cat /tmp/lifecycle-ready"
	if output := f.controlOutput(t, "exec", id, "/bin/busybox", "sh", "-c", readMarker); output != "ready" {
		t.Fatalf("detached stdio failed: %q", output)
	}
	f.controlOutput(t, "exec", id, "/bin/busybox", "touch", "/tmp/lifecycle-continue")
	readDone := "while [ ! -f /tmp/lifecycle-done ]; do /bin/busybox sleep 0.05; done; /bin/busybox cat /tmp/lifecycle-done"
	if output := f.controlOutput(t, "exec", id, "/bin/busybox", "sh", "-c", readDone); output != "done" {
		t.Fatalf("detached output after CLI exit: %q", output)
	}
	for _, operation := range []string{"pause", "resume"} {
		f.controlOutput(t, operation, id)
	}
	f.controlOutput(t, "kill", id, "KILL")
	f.startWait(t, id, false).result(t, id, 137)
	f.controlOutput(t, "delete", id)
	f.waitAbsent(t, id)
}

// Detached output is drained inside the Sentry, so a Supervisor replacement
// leaves the guest's writes working; the loop exits 9 on the first failure.
// The loop uses only shell builtins: executors still being born when the
// Supervisor dies are outside this test.
func (f *androidFixture) detachedSupervisorDeath(t *testing.T) {
	script := "i=0; while echo $i; do i=$((i+1)); echo $i > /tmp/count; done; exit 9"
	command := f.command(t, []string{"sh", "-c", script})
	command.Args = slices.Insert(command.Args, len(command.Args)-1, "--detach")
	id := command.Args[len(command.Args)-1]
	f.cleanupContainer(t, id)
	startCLI(t, command).success(t)
	pid := strings.TrimSpace(f.adb(t, "shell", "pidof", "com.github.rosetta.app:supervisor"))
	if strings.ContainsAny(pid, " \n\r") || pid == "" {
		t.Fatalf("ambiguous Supervisor PID %q", pid)
	}
	f.adb(t, "shell", "am", "crash", pid)
	count := func() int {
		// The redirection truncates before writing; retry an empty read.
		for {
			output := strings.TrimSpace(f.controlOutput(t, "exec", id, "/bin/busybox", "cat", "/tmp/count"))
			if output == "" {
				continue
			}
			value, err := strconv.Atoi(output)
			if err != nil {
				t.Fatalf("guest counter %q: %v", output, err)
			}
			return value
		}
	}
	first := count()
	for deadline := time.Now().Add(30 * time.Second); count() < first+20; time.Sleep(200 * time.Millisecond) {
		if time.Now().After(deadline) {
			t.Fatalf("guest output stalled after Supervisor death: %s", f.controlOutput(t, "state", id))
		}
	}
	if state := f.checkState(t, id, specs.StateRunning, 0); state.Bundle != command.Args[len(command.Args)-3] {
		t.Fatalf("Supervisor recovery lost the bundle: %+v", state)
	}
	f.controlOutput(t, "kill", id, "KILL")
	f.startWait(t, id, false).result(t, id, 137)
	f.controlOutput(t, "delete", id)
	f.waitAbsent(t, id)
}

func (f *androidFixture) detachedExit(t *testing.T) {
	command := f.command(t, []string{"sh", "-c", "exit 37"})
	command.Args = slices.Insert(command.Args, len(command.Args)-1, "--detach")
	id := command.Args[len(command.Args)-1]
	f.cleanupContainer(t, id)
	startCLI(t, command).success(t)
	f.startWait(t, id, false).result(t, id, 37)
	f.checkState(t, id, specs.StateStopped, 37)
	if ids := f.controlOutput(t, "list", "--format=json", "--quiet"); !slices.Contains(strings.Split(ids, "\n"), id) {
		t.Fatalf("quiet list missing exact ID %q: %q", id, ids)
	}
	type summary struct {
		ID       string `json:"id"`
		Status   string `json:"status"`
		ExitCode int    `json:"exitCode"`
	}
	var listed []summary
	output := f.controlOutput(t, "list", "--format=json")
	if err := json.Unmarshal([]byte(output), &listed); err != nil || !slices.Contains(listed, summary{id, "stopped", 37}) {
		t.Fatalf("JSON list missing stopped container %q with exit code 37: %q (%v)", id, output, err)
	}
}

func (f *androidFixture) lifecycleFailure(t *testing.T) {
	for _, split := range []bool{false, true} {
		name := "run_detach"
		if split {
			name = "create_start"
		}
		t.Run(name, func(t *testing.T) {
			command := f.commandForProcess(t, specs.Process{Args: []string{"/missing-init"}, Cwd: "/"})
			id := command.Args[len(command.Args)-1]
			f.cleanupContainer(t, id)
			if split {
				command.Args[slices.Index(command.Args, "run")] = "create"
				startCLI(t, command).success(t)
				command = exec.CommandContext(t.Context(), f.binary, "--device", f.bridge.serial, "start", id)
			} else {
				command.Args = slices.Insert(command.Args, len(command.Args)-1, "--detach")
			}
			client := startCLI(t, command)
			client.finished(t)
			if client.err == nil || client.stdout.Len() != 0 || !strings.Contains(client.stderr.String(), "/missing-init") {
				t.Fatalf("launch failure: %v stdout=%q stderr=%q", client.err, &client.stdout, &client.stderr)
			}
			if split {
				// A failed init launch terminates Sentry; its existing Binder death
				// path preserves the container with exit status 137.
				f.startWait(t, id, false).result(t, id, 137)
				f.checkState(t, id, specs.StateStopped, 137)
			} else {
				f.waitAbsent(t, id)
			}
		})
	}
}

type cliContainerState struct {
	specs.State
	Paused   bool `json:"paused"`
	ExitCode int  `json:"exitCode"`
}

func (f *androidFixture) checkState(t *testing.T, id string, status specs.ContainerState, exitCode int) cliContainerState {
	t.Helper()
	output := f.controlOutput(t, "state", id)
	var state cliContainerState
	if err := json.Unmarshal([]byte(output), &state); err != nil || state.ID != id || state.Status != status || state.ExitCode != exitCode {
		t.Fatalf("state for %q: got %s (%v), want %s exitCode=%d", id, output, err, status, exitCode)
	}
	return state
}

func (f *androidFixture) checkCreatedSnapshot(t *testing.T, state cliContainerState, bundle string) {
	t.Helper()
	if state.Version != "1.0.2" || state.Bundle != bundle || state.Annotations[fixtureAnnotation] != fixtureAnnotationValue {
		t.Fatalf("created state does not describe the saved bundle: %+v", state)
	}
	for _, row := range strings.Split(f.adb(t, "shell", "ps", "-A", "-o", "PID,NAME"), "\n") {
		fields := strings.Fields(row)
		if len(fields) == 2 && fields[0] == strconv.Itoa(state.Pid) && strings.HasPrefix(fields[1], "com.github.rosetta.app:worker") {
			return
		}
	}
	t.Fatalf("created state PID %d is not an Android worker PID", state.Pid)
}

func (f *androidFixture) cleanupContainer(t *testing.T, id string) {
	t.Helper()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.WithoutCancel(t.Context()), 15*time.Second)
		defer cancel()
		// Explicit delete in the test may already have removed this record.
		_ = exec.CommandContext(ctx, f.binary, "--device", f.bridge.serial, "delete", id).Run()
	})
}

func (f *androidFixture) controlOutput(t *testing.T, args ...string) string {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, f.binary, append([]string{"--device", f.bridge.serial}, args...)...)
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("%v: %v %s", args, err, output)
	}
	return string(output)
}

func (c *cliClient) success(t *testing.T) {
	t.Helper()
	c.finished(t)
	if c.err != nil || c.stdout.Len() != 0 || c.stderr.Len() != 0 {
		t.Fatalf("CLI: %v stdout=%q stderr=%q", c.err, &c.stdout, &c.stderr)
	}
}
