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

	runscpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/runsc"
)

func TestRunUsesCurrentDirectoryByDefault(t *testing.T) {
	t.Chdir(t.TempDir())
	bundle, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile("config.json", []byte("{}"), 0o600); err != nil {
		t.Fatal(err)
	}
	command := commandLine{output: io.Discard}
	start, err := command.parse([]string{"run", "c"})
	if run := start.GetRun(); err != nil || run.GetContainer().GetContainerId() != "c" ||
		run.GetContainer().GetSpecJson() != "{}" || run.GetDetach() || run.GetContainer().GetBundlePath() != bundle {
		t.Fatalf("run=%v error=%v", run, err)
	}
}

func TestDetachedAndSplitLifecycleOptions(t *testing.T) {
	bundle := t.TempDir()
	if err := os.WriteFile(filepath.Join(bundle, "config.json"), []byte("{}"), 0o600); err != nil {
		t.Fatal(err)
	}
	command := commandLine{output: io.Discard}
	start, err := command.parse([]string{"run", "--bundle", bundle, "--detach", "c"})
	if run := start.GetRun(); err != nil || run.GetContainer().GetContainerId() != "c" ||
		run.GetContainer().GetSpecJson() != "{}" || run.GetContainer().GetBundlePath() != bundle || !run.GetDetach() {
		t.Fatalf("run=%v error=%v", run, err)
	}
	created, err := command.parse([]string{"create", "--bundle", bundle, "c"})
	if err != nil || created.GetCreate().GetContainerId() != "c" ||
		created.GetCreate().GetSpecJson() != "{}" || created.GetCreate().GetBundlePath() != bundle {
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
		env := []string{"LANG=C", "X=two words=雪", "X="}
		args := append([]string{"--device", "host-device", "exec",
			"--cwd=/guest", "--env", env[0], "--env=" + env[1], "--env", env[2], "c"}, separator...)
		args = append(args, want...)
		start, err := command.parse(args)
		request := start.GetExec().GetRequest().GetOverrides()
		if err != nil || command.device != "host-device" || request.GetCwd() != "/guest" ||
			!reflect.DeepEqual(request.GetEnv(), env) || !reflect.DeepEqual(request.GetArgv(), want) {
			t.Fatalf("device=%q exec=%v error=%v", command.device, start.GetExec(), err)
		}
	}
	for _, invalid := range [][]string{{"--cwd", "relative"}, {"--env", "MISSING_VALUE"}} {
		command := commandLine{output: io.Discard}
		args := append([]string{"exec"}, invalid...)
		if start, err := command.parse(append(args, "c", "/bin/program")); err == nil {
			t.Fatalf("exec accepted %q: %v", invalid, start)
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
		if err != nil || restore.GetContainer().GetContainerId() != "c" || restore.GetImagePath() != image ||
			restore.GetContainer().GetSpecJson() != "{}" || restore.GetContainer().GetBundlePath() != bundle || restore.GetDetach() != detach {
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

func TestProcessListFormats(t *testing.T) {
	for _, test := range []struct {
		args   []string
		format runscpb.Ps_Format
	}{
		{[]string{"ps", "c"}, runscpb.Ps_TABLE},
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
	var output bytes.Buffer
	command := commandLine{output: &output}
	start, err := command.parse([]string{"run", "--help"})
	if !errors.Is(err, flag.ErrHelp) || start != nil || output.Len() == 0 {
		t.Fatalf("start=%v error=%v output=%q", start, err, output.String())
	}
}

func TestInvalidCommandArguments(t *testing.T) {
	t.Chdir(t.TempDir())
	if err := os.WriteFile("config.json", []byte("{}"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, args := range [][]string{
		nil,
		{"status", "c"},
		{"help", "run", "exec"},
		{"list", "--device", "phone"},
		{"list", "--quiet", "--format=yaml"},
		{"list", "extra"},
		{"state", ""},
		{"pause", "c", "extra"},
		{"run", "--bundle", "missing", "c"},
		{"run", "c", "--detach"},
		{"exec", "c", "--"},
		{"kill", "c", "NOPE"},
		{"ps", "--format", "yaml", "c"},
		{"checkpoint", "c"},
		{"restore", "c"},
	} {
		command := commandLine{output: io.Discard}
		if start, err := command.parse(args); err == nil || errors.Is(err, flag.ErrHelp) || start != nil {
			t.Errorf("args=%q start=%v error=%v", args, start, err)
		}
	}
}
