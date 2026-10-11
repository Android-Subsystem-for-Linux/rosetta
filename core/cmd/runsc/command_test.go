//go:build android && arm64

package main

import (
	"os"
	"path/filepath"
	"testing"

	"golang.org/x/sys/unix"
)

func TestValuedGlobalFlagsAreSkippedBeforeTheSubcommand(t *testing.T) {
	bundle := t.TempDir()
	if err := os.WriteFile(filepath.Join(bundle, "config.json"), []byte(`{"ociVersion":"1.0.2"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	start, err := parseCommand([]string{"runsc", "-platform", "rosetta", "-network", "none", "run", "--bundle", bundle, "c"})
	if err != nil {
		t.Fatal(err)
	}
	run := start.GetRun()
	if run.GetContainerId() != "c" || run.GetSpecJson() != `{"ociVersion":"1.0.2"}` {
		t.Fatalf("run = %v", run)
	}
}

func TestBooleanGlobalFlagDoesNotConsumeTheSubcommand(t *testing.T) {
	start, err := parseCommand([]string{"runsc", "-debug", "state", "c"})
	if err != nil || start.GetState().GetContainerId() != "c" {
		t.Fatalf("state = %v, %v", start, err)
	}
}

func TestGlobalBundleAcceptsSeparateAndInlineForms(t *testing.T) {
	bundle := t.TempDir()
	if err := os.WriteFile(filepath.Join(bundle, "config.json"), []byte("{}"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, argv := range [][]string{
		{"runsc", "--bundle=" + bundle, "run", "c"},
		{"runsc", "-bundle=" + bundle, "run", "c"},
		{"runsc", "-b", bundle, "run", "c"},
		{"runsc", "run", "-b", bundle, "c"},
	} {
		if start, err := parseCommand(argv); err != nil || start.GetRun().GetSpecJson() != "{}" {
			t.Fatalf("%v: %v, %v", argv, start, err)
		}
	}
}

func TestKillAcceptsNumbersAndNamesAndAll(t *testing.T) {
	for argv, want := range map[string]int32{"9": 9, "KILL": int32(unix.SIGKILL), "SIGUSR1": int32(unix.SIGUSR1)} {
		start, err := parseCommand([]string{"runsc", "kill", "--all", "c", argv})
		if err != nil || start.GetKill().GetSignal() != want || !start.GetKill().GetAll() {
			t.Fatalf("kill %s = %v, %v", argv, start, err)
		}
	}
	if start, err := parseCommand([]string{"runsc", "kill", "c"}); err != nil || start.GetKill().GetSignal() != int32(unix.SIGTERM) {
		t.Fatalf("default kill = %v, %v", start, err)
	}
}

func TestUsageErrorsAreReportedLocally(t *testing.T) {
	for _, argv := range [][]string{
		{"runsc"},
		{"runsc", "-network", "none"},
		{"runsc", "--bundle"},
		{"runsc", "unknown"},
		{"runsc", "state"},
		{"runsc", "exec", "c"},
		{"runsc", "exec", "c", "--"},
		{"runsc", "run", "c"},
		{"runsc", "run", "--bundle", "/nonexistent", "c"},
		{"runsc", "kill", "c", "NOPE"},
	} {
		if start, err := parseCommand(argv); err == nil {
			t.Fatalf("%v accepted as %v", argv, start)
		}
	}
}
