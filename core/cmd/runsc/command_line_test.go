package main

import (
	"bytes"
	"errors"
	"flag"
	"io"
	"os"
	"path/filepath"
	"reflect"
	"strconv"
	"testing"

	runscpb "github.com/LukeXeon/rosetta/core/api/rosetta/runsc/v1"
)

func TestDeviceOptionAndBundleForms(t *testing.T) {
	bundle := t.TempDir()
	if err := os.WriteFile(filepath.Join(bundle, "config.json"), []byte(`{"ociVersion":"1.0.2"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, test := range []struct {
		name string
		args []string
	}{
		{"separate", []string{"--device", "emulator-5554", "run", "--bundle", bundle, "c"}},
		{"inline", []string{"--device=emulator-5554", "run", "--bundle=" + bundle, "c"}},
		{"go_flag_style", []string{"-device", "emulator-5554", "run", "-bundle", bundle, "c"}},
	} {
		t.Run(test.name, func(t *testing.T) {
			command := commandLine{output: io.Discard}
			start, err := command.parse(test.args)
			if err != nil {
				t.Fatal(err)
			}
			run := start.GetRun()
			if command.device != "emulator-5554" || run.GetContainerId() != "c" || run.GetSpecJson() != `{"ociVersion":"1.0.2"}` {
				t.Fatalf("device=%q run=%v", command.device, run)
			}
		})
	}
}

func TestRunUsesCurrentDirectoryByDefault(t *testing.T) {
	t.Chdir(t.TempDir())
	if err := os.WriteFile("config.json", []byte("{}"), 0o600); err != nil {
		t.Fatal(err)
	}
	command := commandLine{output: io.Discard}
	start, err := command.parse([]string{"run", "c"})
	if err != nil || start.GetRun().GetContainerId() != "c" || start.GetRun().GetSpecJson() != "{}" {
		t.Fatalf("run=%v error=%v", start, err)
	}
}

func TestDetachedAndSplitLifecycleOptions(t *testing.T) {
	bundle := t.TempDir()
	if err := os.WriteFile(filepath.Join(bundle, "config.json"), []byte("{}"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, detach := range []bool{false, true} {
		command := commandLine{output: io.Discard}
		args := []string{"run", "--bundle", bundle, "--detach=" + strconv.FormatBool(detach), "c"}
		start, err := command.parse(args)
		request := start.GetRun()
		if err != nil || request.GetContainerId() != "c" || request.GetSpecJson() != "{}" || request.GetDetach() != detach {
			t.Fatalf("run=%v error=%v", request, err)
		}
	}
	command := commandLine{output: io.Discard}
	created, err := command.parse([]string{"create", "--bundle", bundle, "c"})
	if err != nil || created.GetCreate().GetContainerId() != "c" || created.GetCreate().GetSpecJson() != "{}" {
		t.Fatalf("create=%v error=%v", created, err)
	}
	started, err := command.parse([]string{"start", "c"})
	if err != nil || started.GetStartContainer().GetContainerId() != "c" {
		t.Fatalf("start=%v error=%v", started, err)
	}
}

func TestExecPreservesGuestOptionsAndEmptyArguments(t *testing.T) {
	want := []string{"/bin/program", "--device", "guest-device", "--help", "", "two words", "--"}
	for _, separator := range [][]string{nil, {"--"}} {
		command := commandLine{output: io.Discard}
		args := append([]string{"--device", "host-device", "exec", "c"}, separator...)
		args = append(args, want...)
		start, err := command.parse(args)
		if err != nil || command.device != "host-device" || !reflect.DeepEqual(start.GetExec().GetArgv(), want) {
			t.Fatalf("device=%q exec=%v error=%v", command.device, start.GetExec(), err)
		}
	}
}

func TestCheckpointAndRestoreOptions(t *testing.T) {
	bundle := t.TempDir()
	if err := os.WriteFile(filepath.Join(bundle, "config.json"), []byte("{}"), 0o600); err != nil {
		t.Fatal(err)
	}
	const image = "/data/user/0/com.example/files/checkpoints/c"
	for _, test := range []struct {
		name  string
		args  []string
		leave bool
	}{
		{"default", []string{"checkpoint", "--image-path", image, "c"}, false},
		{"leave_running", []string{"checkpoint", "--image-path=" + image, "--leave-running", "c"}, true},
	} {
		t.Run(test.name, func(t *testing.T) {
			command := commandLine{output: io.Discard}
			start, err := command.parse(test.args)
			checkpoint := start.GetCheckpoint()
			if err != nil || checkpoint.GetContainerId() != "c" || checkpoint.GetImagePath() != image || checkpoint.GetLeaveRunning() != test.leave {
				t.Fatalf("checkpoint=%v error=%v", checkpoint, err)
			}
		})
	}
	for _, detach := range []bool{false, true} {
		command := commandLine{output: io.Discard}
		start, err := command.parse([]string{"restore", "--bundle", bundle, "--image-path", image, "--detach=" + strconv.FormatBool(detach), "c"})
		restore := start.GetRestore()
		if err != nil || restore.GetContainerId() != "c" || restore.GetImagePath() != image || restore.GetSpecJson() != "{}" || restore.GetDetach() != detach {
			t.Fatalf("restore=%v error=%v", restore, err)
		}
	}
}

func TestKillOptionsAndLinuxSignals(t *testing.T) {
	for _, test := range []struct {
		name   string
		args   []string
		signal int32
		all    bool
	}{
		{"default", []string{"c"}, 15, false},
		{"all", []string{"--all", "c", "KILL"}, 9, true},
		{"all_false", []string{"--all=false", "c", "9"}, 9, false},
		{"linux_usr1", []string{"c", "SIGUSR1"}, 10, false},
	} {
		t.Run(test.name, func(t *testing.T) {
			command := commandLine{output: io.Discard}
			start, err := command.parse(append([]string{"kill"}, test.args...))
			if err != nil || start.GetKill().GetContainerId() != "c" || start.GetKill().GetSignal() != test.signal || start.GetKill().GetAll() != test.all {
				t.Fatalf("kill=%v error=%v", start.GetKill(), err)
			}
		})
	}
}

func TestWaitReferencesAnExistingContainer(t *testing.T) {
	command := commandLine{output: io.Discard}
	start, err := command.parse([]string{"--device", "phone", "wait", "container-α"})
	if err != nil || command.device != "phone" || start.GetWait().GetContainerId() != "container-α" {
		t.Fatalf("wait=%v device=%q error=%v", start.GetWait(), command.device, err)
	}
}

func TestProcessListFormats(t *testing.T) {
	for _, test := range []struct {
		args   []string
		format runscpb.Ps_Format
	}{
		{[]string{"ps", "c"}, runscpb.Ps_TABLE},
		{[]string{"ps", "--format", "table", "c"}, runscpb.Ps_TABLE},
		{[]string{"ps", "--format=json", "c"}, runscpb.Ps_JSON},
	} {
		command := commandLine{output: io.Discard}
		start, err := command.parse(test.args)
		if err != nil || start.GetPs().GetContainerId() != "c" || start.GetPs().GetFormat() != test.format {
			t.Fatalf("ps=%v error=%v", start.GetPs(), err)
		}
	}
}

func TestHelpDoesNotReadBundle(t *testing.T) {
	t.Chdir(t.TempDir())
	for _, args := range [][]string{
		{"--help"}, {"-h"}, {"help"}, {"help", "run"},
		{"run", "--bundle", "/does-not-exist", "--help"},
		{"--device", "phone", "help", "exec"},
		{"kill", "--help"}, {"list", "--help"}, {"state", "--help"},
		{"delete", "--help"}, {"pause", "--help"}, {"resume", "--help"},
		{"wait", "--help"},
		{"ps", "--help"},
		{"checkpoint", "--help"}, {"restore", "--bundle", "/does-not-exist", "--help"},
		{"create", "--bundle", "/does-not-exist", "--help"}, {"start", "--help"},
		{"spec", "--help"}, {"help", "spec"},
	} {
		var output bytes.Buffer
		command := commandLine{output: &output}
		start, err := command.parse(args)
		if !errors.Is(err, flag.ErrHelp) || start != nil || output.Len() == 0 {
			t.Fatalf("args=%q start=%v error=%v output=%q", args, start, err, output.String())
		}
	}
}

func TestUsageErrorsAreReportedLocally(t *testing.T) {
	for _, test := range []struct {
		name string
		args []string
	}{
		{"no_command", nil},
		{"unknown_command", []string{"unknown"}},
		{"unsupported_command", []string{"status", "c"}},
		{"missing_device", []string{"--device"}},
		{"empty_device", []string{"--device=", "list"}},
		{"unknown_global", []string{"--debug", "list"}},
		{"unsupported_platform", []string{"--platform", "rosetta", "list"}},
		{"unsupported_network", []string{"--network=none", "list"}},
		{"global_bundle", []string{"--bundle", "/tmp", "run", "c"}},
		{"late_device", []string{"list", "--device", "phone"}},
		{"late_bundle", []string{"run", "c", "--bundle", "/tmp"}},
		{"bundle_alias", []string{"run", "-b", "/tmp", "c"}},
		{"missing_bundle_value", []string{"run", "--bundle"}},
		{"missing_bundle", []string{"run", "--bundle", "/does-not-exist", "c"}},
		{"extra_run_argument", []string{"run", "c", "extra"}},
		{"invalid_detach", []string{"run", "--detach=invalid", "c"}},
		{"late_detach", []string{"run", "c", "--detach"}},
		{"missing_create_id", []string{"create"}},
		{"empty_create_id", []string{"create", ""}},
		{"extra_create_argument", []string{"create", "c", "extra"}},
		{"missing_create_bundle", []string{"create", "--bundle", "/does-not-exist", "c"}},
		{"missing_start_id", []string{"start"}},
		{"empty_start_id", []string{"start", ""}},
		{"extra_start_argument", []string{"start", "c", "extra"}},
		{"unsupported_start_bundle", []string{"start", "--bundle", "/tmp", "c"}},
		{"missing_state_id", []string{"state"}},
		{"empty_state_id", []string{"state", ""}},
		{"extra_state_argument", []string{"state", "c", "extra"}},
		{"extra_delete_argument", []string{"delete", "c", "extra"}},
		{"extra_pause_argument", []string{"pause", "c", "extra"}},
		{"extra_resume_argument", []string{"resume", "c", "extra"}},
		{"missing_wait_id", []string{"wait"}},
		{"empty_wait_id", []string{"wait", ""}},
		{"extra_wait_argument", []string{"wait", "c", "extra"}},
		{"unsupported_wait_pid", []string{"wait", "--pid", "1", "c"}},
		{"unsupported_wait_checkpoint", []string{"wait", "--checkpoint", "c"}},
		{"missing_ps_id", []string{"ps"}},
		{"empty_ps_id", []string{"ps", ""}},
		{"extra_ps_argument", []string{"ps", "c", "extra"}},
		{"unknown_ps_format", []string{"ps", "--format", "yaml", "c"}},
		{"missing_ps_format", []string{"ps", "--format"}},
		{"extra_list_argument", []string{"list", "extra"}},
		{"missing_exec_id", []string{"exec"}},
		{"missing_exec_command", []string{"exec", "c", "--"}},
		{"unsupported_exec_flag", []string{"exec", "--detach", "c", "true"}},
		{"missing_kill_id", []string{"kill"}},
		{"extra_kill_argument", []string{"kill", "c", "9", "extra"}},
		{"invalid_signal", []string{"kill", "c", "NOPE"}},
		{"invalid_all", []string{"kill", "--all=invalid", "c"}},
		{"late_all", []string{"kill", "c", "--all"}},
		{"missing_checkpoint_image", []string{"checkpoint", "c"}},
		{"missing_checkpoint_id", []string{"checkpoint", "--image-path", "/data/c"}},
		{"late_leave_running", []string{"checkpoint", "--image-path", "/data/c", "c", "--leave-running"}},
		{"missing_restore_image", []string{"restore", "c"}},
		{"invalid_restore_detach", []string{"restore", "--detach=invalid", "c"}},
		{"missing_restore_bundle", []string{"restore", "--bundle", "/does-not-exist", "--image-path", "/data/c", "c"}},
		{"extra_restore_argument", []string{"restore", "--image-path", "/data/c", "c", "extra"}},
		{"extra_help_argument", []string{"help", "run", "exec"}},
		{"unknown_help_topic", []string{"help", "--device=phone"}},
	} {
		t.Run(test.name, func(t *testing.T) {
			var output bytes.Buffer
			command := commandLine{output: &output}
			start, err := command.parse(test.args)
			if err == nil || errors.Is(err, flag.ErrHelp) || start != nil || output.Len() != 0 {
				t.Fatalf("args=%q start=%v error=%v stdout=%q", test.args, start, err, output.String())
			}
		})
	}
}
