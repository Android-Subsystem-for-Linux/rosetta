//go:build linux || android

package appfs

import (
	"os"
	"os/exec"
	"strconv"
	"strings"
	"syscall"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"
	"golang.org/x/sys/unix"
)

// The child dies at an actual native/SQL boundary. No Go defer or compensation
// runs; the next independent backend must repair the persisted operation.
func TestRecoverySubprocess(t *testing.T) {
	action := os.Getenv("FILEBACKEND_RECOVERY_ACTION")
	if action == "" {
		return
	}
	kind, err := strconv.Atoi(os.Getenv("FILEBACKEND_RECOVERY_KIND"))
	if err != nil {
		t.Fatal(err)
	}
	hook := func(point string, op *operation) {
		if op.Kind == kind && point == os.Getenv("FILEBACKEND_RECOVERY_POINT") {
			if err := unix.Kill(os.Getpid(), unix.SIGKILL); err != nil {
				t.Fatal(err)
			}
			os.Exit(99)
		}
	}
	backend := &Backend{onStep: hook}
	if _, err := backend.open(os.Getenv("FILEBACKEND_RECOVERY_DATA"), assets.New()); err != nil {
		t.Fatal(err)
	}
	defer func() { _ = backend.Close() }()
	fd, err := unix.Open(os.Getenv("FILEBACKEND_RECOVERY_ROOT"), unix.O_PATH|unix.O_DIRECTORY|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	root, err := backend.Root(fd, false)
	if err != nil {
		t.Fatal(err)
	}
	defer root.Close()
	parent := root.(*File)
	switch action {
	case "create", "ancestor-create":
		if action == "ancestor-create" {
			ancestor, err := parent.Lookup("ancestor")
			if err != nil {
				t.Fatal(err)
			}
			defer ancestor.Close()
			nested, err := ancestor.Lookup("parent")
			if err != nil {
				t.Fatal(err)
			}
			defer nested.Close()
			if err := ancestor.Chmod(0); err != nil {
				t.Fatal(err)
			}
			parent = nested.(*File)
		}
		file, dataFD, err := parent.Create("new", unix.O_RDWR, 0o400, 42, 43)
		if err != nil {
			t.Fatal(err)
		}
		file.Close()
		_ = unix.Close(dataFD)
	case "directory":
		file, err := parent.Mkdir("new", 0o400, 42, 43)
		if err != nil {
			t.Fatal(err)
		}
		file.Close()
	case "symlink":
		file, err := parent.Symlink("new", "original-target", 42, 43)
		if err != nil {
			t.Fatal(err)
		}
		file.Close()
	case "convert":
		original, err := parent.Lookup("a")
		if err != nil {
			t.Fatal(err)
		}
		defer original.Close()
		from := nameRef{parent: parent, name: "a"}
		to := nameRef{parent: parent, name: "b"}
		unlock, err := backend.lockNames(true, false, []*File{original.(*File)}, &from, &to)
		if err != nil {
			t.Fatal(err)
		}
		defer unlock()
		file, err := parent.convertLinkLocked(original.(*File), &from, "b")
		if err != nil {
			t.Fatal(err)
		}
		file.Close()
	case "add":
		original, err := parent.Lookup("a")
		if err != nil {
			t.Fatal(err)
		}
		defer original.Close()
		to := nameRef{parent: parent, name: "c"}
		unlock, err := backend.lockNames(true, false, []*File{original.(*File)}, &to)
		if err != nil {
			t.Fatal(err)
		}
		defer unlock()
		row, found, err := backend.store.findLink(original.(*File).id)
		if err != nil || !found {
			t.Fatalf("missing object: %v", err)
		}
		file, err := parent.linkAliasLocked(row, "c")
		if err != nil {
			t.Fatal(err)
		}
		file.Close()
	case "unlink":
		if err := parent.Unlink("b", 0); err != nil {
			t.Fatal(err)
		}
	case "rename":
		if err := parent.Rename("replacement", parent, "b", 0); err != nil {
			t.Fatal(err)
		}
	case "dac":
		original, err := parent.Lookup("a")
		if err != nil {
			t.Fatal(err)
		}
		defer original.Close()
		dataFD, err := original.Open(unix.O_RDONLY)
		if err != nil {
			t.Fatal(err)
		}
		_ = unix.Close(dataFD)
	case "directory-dac":
		file, err := parent.Lookup("a")
		if err != nil {
			t.Fatal(err)
		}
		file.Close()
	case "fd-dac":
		original, err := backend.Root(3, false)
		if err != nil {
			t.Fatal(err)
		}
		defer original.Close()
		dataFD, err := original.Open(unix.O_RDONLY)
		if err != nil {
			t.Fatal(err)
		}
		_ = unix.Close(dataFD)
	case "recover":
		if err := backend.recover(nil); err != nil {
			t.Fatal(err)
		}
	default:
		t.Fatalf("unknown action %q", action)
	}
	t.Fatalf("checkpoint was not reached: %s/%d/%s", action, kind, os.Getenv("FILEBACKEND_RECOVERY_POINT"))
}

type crashCase struct {
	t     *testing.T
	data  string
	path  string
	extra []*os.File
}

func (c *crashCase) kill(action string, kind int, point string) {
	c.t.Helper()
	command := exec.Command(os.Args[0], "-test.run=^TestRecoverySubprocess$", "-test.v")
	command.Env = append(os.Environ(), "FILEBACKEND_RECOVERY_ACTION="+action, "FILEBACKEND_RECOVERY_KIND="+strconv.Itoa(kind), "FILEBACKEND_RECOVERY_POINT="+point, "FILEBACKEND_RECOVERY_DATA="+c.data, "FILEBACKEND_RECOVERY_ROOT="+c.path)
	command.ExtraFiles = c.extra
	output, err := command.CombinedOutput()
	exit, ok := err.(*exec.ExitError)
	if !ok {
		c.t.Fatalf("child did not die: %v\n%s", err, output)
	}
	status, ok := exit.Sys().(syscall.WaitStatus)
	if !ok || !status.Signaled() || status.Signal() != syscall.SIGKILL {
		c.t.Fatalf("child failed instead of reaching checkpoint: %v\n%s", err, output)
	}
}

func (c *crashCase) clean(f *fixture) {
	c.t.Helper()
	pending, err := f.fs.store.operations()
	if err != nil || len(pending) != 0 {
		c.t.Fatalf("remaining operations: %d %v", len(pending), err)
	}
	var scopes int
	if err := f.fs.store.db.QueryRow(`SELECT COUNT(*) FROM file_operation_scopes`).Scan(&scopes); err != nil || scopes != 0 {
		c.t.Fatalf("remaining scopes: %d %v", scopes, err)
	}
	names, err := os.ReadDir(c.path)
	if err != nil {
		c.t.Fatal(err)
	}
	for _, name := range names {
		if strings.HasPrefix(name.Name(), ".filebackend-") {
			c.t.Fatalf("staging entry retained: %s", name.Name())
		}
	}
}
