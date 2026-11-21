package main

import (
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestAndroidRestore(t *testing.T) {
	f := newAndroidFixture(t)
	for _, mode := range []string{"detached", "foreground"} {
		t.Run("from_"+mode, func(t *testing.T) {
			bundle, image, id := f.checkpointForRestore(t, mode == "detached")
			t.Run("detached", func(t *testing.T) { f.restoredLifecycle(t, bundle, image, id+"-detached", true) })
			t.Run("foreground", func(t *testing.T) { f.restoredLifecycle(t, bundle, image, id+"-foreground", false) })
			t.Run("missing_image", func(t *testing.T) {
				failedID := id + "-missing"
				f.cleanupContainer(t, failedID)
				client := startCLI(t, exec.CommandContext(t.Context(), f.binary, "--device", f.bridge.serial,
					"restore", "--detach", "--bundle", bundle, "--image-path", image+"-missing", failedID))
				client.finished(t)
				if client.err == nil || client.stdout.Len() != 0 || !strings.Contains(client.stderr.String(), "checkpoint.img") {
					t.Fatalf("missing image: %v stdout=%q stderr=%q", client.err, &client.stdout, &client.stderr)
				}
				f.waitAbsent(t, failedID)
			})
		})
	}
}

func (f *androidFixture) checkpointForRestore(t *testing.T, detach bool) (string, string, string) {
	t.Helper()
	script := "printf saved > /tmp/marker; while [ ! -f /tmp/continue ]; do /bin/busybox sleep 0.1; done; " +
		"if read ignored; then exit 71; fi; /bin/busybox head -c 262144 /dev/zero; printf resumed; printf resumed-error >&2; exit 37"
	command := f.command(t, []string{"sh", "-c", script})
	id, bundle := command.Args[len(command.Args)-1], command.Args[len(command.Args)-2]
	image := filepath.Dir(f.root) + "/" + id + "-checkpoint"
	f.cleanupContainer(t, id)
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.WithoutCancel(t.Context()), 15*time.Second)
		defer cancel()
		if _, err := f.bridge.execute(ctx, "shell", "run-as", "com.github.rosetta.app", "rm", "-rf", image); err != nil {
			t.Errorf("checkpoint cleanup: %v", err)
		}
	})
	if detach {
		command.Args = slices.Insert(command.Args, len(command.Args)-1, "--detach")
	}
	client := startCLI(t, command)
	if detach {
		client.success(t)
	} else {
		f.waitForProcesses(t, id, 2)
	}
	ready := "while [ ! -f /tmp/marker ]; do /bin/busybox sleep 0.1; done; /bin/busybox cat /tmp/marker"
	if output := f.controlOutput(t, "exec", id, "/bin/busybox", "sh", "-c", ready); output != "saved" {
		t.Fatalf("checkpoint marker: %q", output)
	}
	f.controlOutput(t, "checkpoint", "--image-path", image, id)
	if detach {
		f.startWait(t, id, false).result(t, id, 0)
		f.controlOutput(t, "delete", id)
	} else {
		client.success(t)
	}
	f.waitAbsent(t, id)

	// Restore must continue saved tasks instead of executing the new argv.
	data, err := os.ReadFile(filepath.Join(bundle, "config.json"))
	if err != nil {
		t.Fatal(err)
	}
	var spec specs.Spec
	if err := json.Unmarshal(data, &spec); err != nil {
		t.Fatal(err)
	}
	spec.Process.Args = []string{"/missing-program-that-must-not-run"}
	data, err = json.Marshal(spec)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(bundle, "config.json"), data, 0o600); err != nil {
		t.Fatal(err)
	}
	return bundle, image, id
}

func (f *androidFixture) restoredLifecycle(t *testing.T, bundle, image, id string, detach bool) {
	t.Helper()
	f.cleanupContainer(t, id)
	args := []string{"--device", f.bridge.serial, "restore", "--bundle", bundle, "--image-path", image}
	if detach {
		args = append(args, "--detach")
	}
	client := startCLI(t, exec.CommandContext(t.Context(), f.binary, append(args, id)...))
	if detach {
		client.success(t)
	} else {
		f.waitForProcesses(t, id, 2)
	}
	if output := f.controlOutput(t, "exec", id, "/bin/busybox", "cat", "/tmp/marker"); output != "saved" {
		t.Fatalf("restored tmpfs: %q", output)
	}
	f.controlOutput(t, "exec", id, "/bin/busybox", "sh", "-c", "for fd in 0 1 2; do /bin/busybox test -p /proc/1/fd/$fd || exit 72; done")
	f.controlOutput(t, "exec", id, "/bin/busybox", "touch", "/tmp/continue")
	if detach {
		f.startWait(t, id, false).result(t, id, 37)
		if state := f.checkState(t, id, specs.StateStopped, 37); state.Bundle != bundle {
			t.Fatalf("detached restore lost the bundle: %+v", state)
		}
		f.controlOutput(t, "delete", id)
	} else {
		client.finished(t)
		exit, ok := client.err.(*exec.ExitError)
		if !ok || exit.ExitCode() != 37 || client.stdout.String() != strings.Repeat("\x00", 262144)+"resumed" || client.stderr.String() != "resumed-error" {
			t.Fatalf("foreground restore: %v stdout bytes=%d stderr=%q", client.err, client.stdout.Len(), &client.stderr)
		}
	}
	f.waitAbsent(t, id)
}
