package main

import (
	"bytes"
	"errors"
	"os"
	"os/exec"
	"reflect"
	"regexp"
	"slices"
	"strings"
	"testing"
)

func TestCommandLineProcess(t *testing.T) {
	if os.Getenv("ROSETTA_RUNSC_TEST_PROCESS") == "1" {
		os.Args = append([]string{"runsc"}, os.Args[slices.Index(os.Args, "--")+1:]...)
		os.Exit(run())
	}
	entry := "^" + regexp.QuoteMeta(t.Name()) + "$"
	for _, test := range []struct {
		name   string
		args   []string
		serial string
		code   int
		output bool
	}{
		{"explicit_overrides_environment", []string{"--device", "chosen", "list"}, "chosen", 1, false},
		{"environment_default", []string{"list"}, "environment-device", 1, false},
		{"help", []string{"--help"}, "", 0, true},
		{"command_help", []string{"help", "run"}, "", 0, true},
		{"bad_option", []string{"--unknown", "list"}, "", 2, false},
		{"empty_device", []string{"--device=", "list"}, "", 2, false},
		{"local_spec", []string{"spec", "--bundle", t.TempDir(), "--rootfs", "/device/root"}, "", 0, false},
		{"spec_write_error", []string{"spec", "--bundle", "/does-not-exist", "--rootfs", "/device/root"}, "", 1, false},
	} {
		t.Run(test.name, func(t *testing.T) {
			log := fixtureADB(t, "Result: Bundle[{accepted=false, error=fixture stop}]")
			t.Setenv("ANDROID_SERIAL", "environment-device")
			t.Setenv("ROSETTA_RUNSC_TEST_PROCESS", "1")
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
			if err != nil {
				t.Fatal(err)
			}
			checkDeviceCalls(t, string(calls), test.serial, test.name == "explicit_overrides_environment")
		})
	}
}

func checkDeviceCalls(t *testing.T, calls, serial string, explicit bool) {
	t.Helper()
	lines := strings.Split(strings.TrimSpace(calls), "\n")
	if len(lines) != 4 {
		t.Fatalf("expected selection, reverse, attach, cleanup: %s", calls)
	}
	first := []string{"get-serialno"}
	if explicit {
		first = append([]string{"-s", serial}, first...)
	}
	if !reflect.DeepEqual(strings.Fields(lines[0]), first) {
		t.Fatalf("device selection: %q", lines[0])
	}
	for _, line := range lines[1:] {
		args := strings.Fields(line)
		if len(args) < 2 || !slices.Equal(args[:2], []string{"-s", serial}) {
			t.Fatalf("request changed devices: %q", line)
		}
	}
}

func TestSelectedDeviceFailureDoesNotUseAnotherDevice(t *testing.T) {
	log := fixtureADB(t)
	t.Setenv("ROSETTA_ADB_REJECT_DEVICE", "missing-device")
	bridge := adbBridge{serial: "missing-device"}
	if err := bridge.open(t.Context(), 43210); err == nil {
		t.Fatal("unavailable device accepted")
	}
	calls, err := os.ReadFile(log)
	if err != nil || string(calls) != "-s missing-device get-serialno\n" {
		t.Fatalf("unexpected fallback calls=%q error=%v", calls, err)
	}
}

func TestDeviceRemainsPinnedAfterEnvironmentChanges(t *testing.T) {
	log := fixtureADB(t, "Result: Bundle[{accepted=true}]")
	bridge := adbBridge{serial: "chosen"}
	if err := bridge.open(t.Context(), 43210); err != nil {
		t.Fatal(err)
	}
	t.Setenv("ANDROID_SERIAL", "another-device")
	for _, operation := range []func() error{
		func() error { return bridge.startSupervisor(t.Context()) },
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
