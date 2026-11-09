package main

import (
	"bytes"
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"testing"
	"time"
)

// TestAndroidWait uses retained containers so waiting after exit cannot race
// with run's automatic deletion. The Android fixture uses only public AIDL.
func TestAndroidWait(t *testing.T) {
	f := newAndroidFixture(t)
	key, err := token()
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(t.Context(), 180*time.Second)
	defer cancel()
	path := "cache/runsc-wait-" + key
	driver := exec.CommandContext(ctx, "adb", "-s", f.bridge.serial, "shell", "am", "instrument", "-w",
		"-e", "class", "com.github.rosetta.app.RunscWaitTest", "-e", "runsc_wait_token", key,
		"-e", "runsc_wait_root", f.root, "com.github.rosetta.app.test/androidx.test.runner.AndroidJUnitRunner")
	var log bytes.Buffer
	driver.Stdout, driver.Stderr = &log, &log
	if err := driver.Start(); err != nil {
		t.Fatal(err)
	}
	done := make(chan struct{})
	var driverError error
	go func() { driverError = driver.Wait(); close(done) }()
	defer func() {
		_, cleanupError := f.bridge.execute(ctx, "shell", "run-as", "com.github.rosetta.app", "touch", path+"/done")
		select {
		case <-done:
			if driverError != nil || !strings.Contains(log.String(), "OK (1 test)") {
				t.Errorf("wait fixture: %v, cleanup=%v\n%s", driverError, cleanupError, &log)
			}
		case <-ctx.Done():
			t.Error("wait fixture did not clean up")
		}
	}()
	containers := f.waitFixture(t, ctx, done, path)
	f.checkWaitCases(t, ctx, containers, key)
}

func (f *androidFixture) checkWaitCases(t *testing.T, ctx context.Context, containers waitContainers, key string) {
	t.Helper()
	running, stopped := containers.Running, containers.Stopped
	t.Run("stopped_and_json_escaping", func(t *testing.T) {
		f.startWait(t, stopped, false).result(t, stopped, 37)
	})
	t.Run("cancel_preserves_container", func(t *testing.T) {
		wait := f.startWait(t, running, true)
		if err := wait.command.Process.Signal(os.Interrupt); err != nil {
			t.Fatal(err)
		}
		wait.finished(t)
		if wait.err == nil || wait.stdout.Len() != 0 {
			t.Fatalf("cancelled wait: %v, stdout=%q", wait.err, &wait.stdout)
		}
		state, err := exec.CommandContext(ctx, f.binary, "--device", f.bridge.serial, "state", running).Output()
		fields := strings.Fields(string(state))
		if err != nil || len(fields) != 3 || fields[1] != "2" {
			t.Fatalf("cancel stopped or deleted the container: %v %s", err, state)
		}
	})
	t.Run("independent_waiters_observe_signal_exit", func(t *testing.T) {
		first, second := f.startWait(t, running, true), f.startWait(t, running, true)
		if output, err := exec.CommandContext(ctx, f.binary, "--device", f.bridge.serial, "kill", running, "TERM").CombinedOutput(); err != nil {
			t.Fatalf("kill: %v %s", err, output)
		}
		first.result(t, running, 143)
		second.result(t, running, 143)
		f.startWait(t, running, false).result(t, running, 143)
	})
	t.Run("sentry_process_death", func(t *testing.T) {
		wait := f.startWait(t, containers.SentryDeath, true)
		f.adb(t, "shell", "am", "crash", strconv.Itoa(containers.SentryPID))
		wait.result(t, containers.SentryDeath, 137)
		f.startWait(t, containers.SentryDeath, false).result(t, containers.SentryDeath, 137)
	})
	t.Run("unknown_container", func(t *testing.T) {
		command := exec.CommandContext(ctx, f.binary, "--device", f.bridge.serial, "wait", "missing-"+key)
		var stderr bytes.Buffer
		command.Stderr = &stderr
		stdout, err := command.Output()
		if err == nil || len(stdout) != 0 || !strings.Contains(stderr.String(), "missing-"+key) {
			t.Fatalf("unknown container: %v, stdout=%q stderr=%q", err, stdout, &stderr)
		}
	})
}

type waitContainers struct {
	Running, Stopped, SentryDeath string
	SentryPID                     int
}

func (f *androidFixture) waitFixture(t *testing.T, ctx context.Context, done <-chan struct{}, path string) waitContainers {
	t.Helper()
	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	for {
		data, err := f.bridge.execute(ctx, "shell", "run-as", "com.github.rosetta.app", "cat", path+"/ready.json")
		if err == nil {
			var containers waitContainers
			if err := json.Unmarshal(data, &containers); err != nil || containers.Running == "" || containers.Stopped == "" || containers.SentryDeath == "" || containers.SentryPID <= 0 {
				t.Fatalf("invalid wait fixture: %v %s", err, data)
			}
			return containers
		}
		select {
		case <-done:
			t.Fatal("Android wait fixture exited before publishing containers")
		case <-ctx.Done():
			t.Fatalf("Android wait fixture not ready: %v", ctx.Err())
		case <-time.After(100 * time.Millisecond):
		}
	}
}

type waitClient struct {
	command        *exec.Cmd
	stdout, stderr bytes.Buffer
	done           chan struct{}
	err            error
}

func (f *androidFixture) startWait(t *testing.T, id string, expectRunning bool) *waitClient {
	t.Helper()
	w := &waitClient{command: exec.CommandContext(t.Context(), f.binary, "--device", f.bridge.serial, "wait", id), done: make(chan struct{})}
	w.command.WaitDelay = 5 * time.Second
	w.command.Stdout, w.command.Stderr = &w.stdout, &w.stderr
	stdin, err := w.command.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := w.command.Start(); err != nil {
		t.Fatal(err)
	}
	go func() { w.err = w.command.Wait(); close(w.done) }()
	t.Cleanup(func() {
		select {
		case <-w.done:
		default:
			_ = w.command.Process.Kill()
			<-w.done
		}
	})
	if !expectRunning {
		_ = stdin.Close()
		return w
	}
	// More input than the transport queues can hold proves the command accepted
	// Start and disabled stdin backpressure, without adding a readiness protocol.
	written := make(chan error, 1)
	go func() {
		_, err := stdin.Write(bytes.Repeat([]byte("x"), 8*1024*1024))
		_ = stdin.Close()
		written <- err
	}()
	select {
	case err := <-written:
		if err != nil {
			t.Fatal(err)
		}
	case <-w.done:
		t.Fatalf("wait exited while the container was running: %v stdout=%q stderr=%q", w.err, &w.stdout, &w.stderr)
	case <-time.After(30 * time.Second):
		t.Fatal("wait stdin blocked command progress")
	}
	return w
}

func (w *waitClient) finished(t *testing.T) {
	t.Helper()
	select {
	case <-w.done:
	case <-time.After(30 * time.Second):
		t.Fatal("wait command did not finish")
	}
}

func (w *waitClient) result(t *testing.T, id string, code int) {
	t.Helper()
	w.finished(t)
	var result struct {
		ID         string `json:"id"`
		ExitStatus int    `json:"exitStatus"`
	}
	err := json.Unmarshal(w.stdout.Bytes(), &result)
	if w.err != nil || w.stderr.Len() != 0 || err != nil || result.ID != id || result.ExitStatus != code {
		t.Fatalf("wait result: cli=%v json=%v stdout=%q stderr=%q", w.err, err, &w.stdout, &w.stderr)
	}
}
