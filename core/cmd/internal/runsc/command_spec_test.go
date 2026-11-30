package runsc

import (
	"encoding/json"
	"errors"
	"io"
	"os"
	"path/filepath"
	"reflect"
	"testing"

	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestSpecCreatesAndroidBundleLocally(t *testing.T) {
	for _, arguments := range [][]string{nil, {"/bin/program", "--help", "", "two words 雪"}} {
		bundle := t.TempDir()
		command := commandLine{output: io.Discard}
		args := append([]string{"spec", "--bundle", bundle, "--rootfs", "/android/root", "--cwd", "/tmp", "--"}, arguments...)
		start, err := command.parse(args)
		if err != nil || start != nil || command.local == nil {
			t.Fatalf("spec parse: start=%v error=%v", start, err)
		}
		name := filepath.Join(bundle, "config.json")
		if _, err := os.Stat(name); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("parse wrote config: %v", err)
		}
		if err := command.local(); err != nil {
			t.Fatal(err)
		}
		data, err := os.ReadFile(name)
		if err != nil {
			t.Fatal(err)
		}
		var spec specs.Spec
		if err := json.Unmarshal(data, &spec); err != nil {
			t.Fatal(err)
		}
		want := arguments
		if len(want) == 0 {
			want = []string{"sh"}
		}
		if spec.Version != "1.0.2" || spec.Root == nil || spec.Root.Path != "/android/root" || !spec.Root.Readonly {
			t.Fatalf("root contract: %s", data)
		}
		if spec.Process == nil || spec.Process.Terminal || spec.Process.Cwd != "/tmp" || !reflect.DeepEqual(spec.Process.Args, want) {
			t.Fatalf("process contract: %s", data)
		}
		mounts := make(map[string]string)
		for _, mount := range spec.Mounts {
			mounts[mount.Destination] = mount.Type
		}
		if !reflect.DeepEqual(mounts, map[string]string{"/proc": "proc", "/dev": "devtmpfs", "/dev/pts": "devpts", "/tmp": "tmpfs"}) {
			t.Fatalf("mounts: %v", mounts)
		}
	}
}

func TestSpecDoesNotReplaceExistingConfig(t *testing.T) {
	t.Chdir(t.TempDir())
	const original = "existing config\n"
	if err := os.WriteFile("config.json", []byte(original), 0o600); err != nil {
		t.Fatal(err)
	}
	command := commandLine{output: io.Discard}
	if _, err := command.parse([]string{"spec", "--rootfs", "/android/root"}); err != nil {
		t.Fatal(err)
	}
	if err := command.local(); !errors.Is(err, os.ErrExist) {
		t.Fatalf("existing file accepted: %v", err)
	}
	data, err := os.ReadFile("config.json")
	if err != nil || string(data) != original {
		t.Fatalf("existing file changed: %v %q", err, data)
	}
}

func TestSpecRejectsInvalidInputsBeforeWriting(t *testing.T) {
	for _, args := range [][]string{
		{"spec"},
		{"spec", "--rootfs", "relative"},
		{"spec", "--rootfs", "/android/root", "--cwd", "relative"},
		{"spec", "--rootfs", "/android/root", "--", ""},
		{"spec", "--netns", "/host/ns"},
	} {
		command := commandLine{output: io.Discard}
		start, err := command.parse(args)
		if err == nil || start != nil || command.local != nil {
			t.Fatalf("invalid args %q: start=%v error=%v", args, start, err)
		}
	}
}
