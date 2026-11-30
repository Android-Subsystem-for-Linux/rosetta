package runsc

import (
	"bytes"
	"errors"
	"os"
	"os/exec"
	"regexp"
	"slices"
	"strings"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/cmd/internal/adb"
)

// TestRunExitCodes runs one command line in a child process, because Run owns
// the process streams and its exit codes.
func TestRunExitCodes(t *testing.T) {
	if os.Getenv("ROSETTA_RUNSC_TEST_PROCESS") == "1" {
		os.Exit(Run(os.Args[slices.Index(os.Args, "--")+1:], os.Getenv("ROSETTA_RUNSC_TEST_DEVICE")))
	}
	entry := "^" + regexp.QuoteMeta(t.Name()) + "$"
	for _, test := range []struct {
		name   string
		args   []string
		serial string
		code   int
		output bool
	}{
		{"attach_failure", []string{"list"}, "chosen", 1, false},
		{"help", []string{"--help"}, "", 0, true},
		{"command_help", []string{"help", "run"}, "", 0, true},
		{"unknown_option", []string{"--device", "phone", "list"}, "", 2, false},
		{"local_spec", []string{"spec", "--bundle", t.TempDir(), "--rootfs", "/device/root"}, "", 0, false},
		{"spec_write_error", []string{"spec", "--bundle", "/does-not-exist", "--rootfs", "/device/root"}, "", 1, false},
	} {
		t.Run(test.name, func(t *testing.T) {
			log := fixtureADB(t, attachError(t, "fixture stop"))
			t.Setenv("ROSETTA_RUNSC_TEST_PROCESS", "1")
			t.Setenv("ROSETTA_RUNSC_TEST_DEVICE", test.serial)
			args := append([]string{"-test.run=" + entry, "--"}, test.args...)
			process := exec.CommandContext(t.Context(), os.Args[0], args...)
			var stdout, stderr bytes.Buffer
			process.Stdout, process.Stderr = &stdout, &stderr
			err := process.Run()
			var exited *exec.ExitError
			if err != nil && !errors.As(err, &exited) {
				t.Fatal(err)
			}
			if process.ProcessState.ExitCode() != test.code {
				t.Fatalf("exit=%d stdout=%q stderr=%q", process.ProcessState.ExitCode(), stdout.String(), stderr.String())
			}
			if (stdout.Len() != 0) != test.output || (stderr.Len() != 0) != (test.code != 0) {
				t.Fatalf("stdout=%q stderr=%q", stdout.String(), stderr.String())
			}
			calls, err := os.ReadFile(log)
			if test.serial == "" {
				if !errors.Is(err, os.ErrNotExist) {
					t.Fatalf("local request called adb: %q, %v", calls, err)
				}
				return
			}
			if err != nil || !strings.Contains(string(calls), "-s "+test.serial+" shell -T content read ") {
				t.Fatalf("attach device=%q calls=%q error=%v", test.serial, calls, err)
			}
		})
	}
}

func TestSelectedDeviceFailureDoesNotUseAnotherDevice(t *testing.T) {
	log := fixtureADB(t)
	t.Setenv("ROSETTA_ADB_REJECT_DEVICE", "missing-device")
	bridge := adbBridge{Device: adb.Device{Serial: "missing-device"}}
	if err := bridge.open(t.Context(), 43210); err == nil {
		t.Fatal("unavailable device accepted")
	}
	calls, err := os.ReadFile(log)
	if err != nil || string(calls) != "-s missing-device get-serialno\n" {
		t.Fatalf("unexpected fallback calls=%q error=%v", calls, err)
	}
}

func TestDeviceRemainsPinnedAfterEnvironmentChanges(t *testing.T) {
	log := fixtureADB(t, attachAccepted(t))
	bridge := adbBridge{Device: adb.Device{Serial: "chosen"}}
	if err := bridge.open(t.Context(), 43210); err != nil {
		t.Fatal(err)
	}
	t.Setenv("ANDROID_SERIAL", "another-device")
	for _, operation := range []func() error{
		func() error { return bridge.StartSupervisor(t.Context()) },
		func() error { return bridge.attach(t.Context(), "token") },
		bridge.close,
	} {
		if err := operation(); err != nil {
			t.Fatal(err)
		}
	}
	calls, err := os.ReadFile(log)
	if err != nil {
		t.Fatal(err)
	}
	for _, line := range strings.Split(strings.TrimSpace(string(calls)), "\n") {
		if !strings.HasPrefix(line, "-s chosen ") {
			t.Fatalf("device changed: %s", calls)
		}
	}
}
