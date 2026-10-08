//go:build android && arm64

package host

import (
	"errors"
	"flag"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

var testOutput = flag.String("rosetta-test-output", "", "standalone device test output")

func TestMain(m *testing.M) {
	flag.Parse()
	if *testOutput != "" {
		file, err := os.OpenFile(*testOutput, os.O_CREATE|os.O_TRUNC|os.O_WRONLY, 0600)
		if err != nil {
			panic(err)
		}
		if err := unix.Dup3(int(file.Fd()), 1, 0); err != nil {
			panic(err)
		}
		if err := unix.Dup3(int(file.Fd()), 2, 0); err != nil {
			panic(err)
		}
		_ = file.Close()
	}
	os.Exit(m.Run())
}

func testHost(t *testing.T) *Host {
	t.Helper()
	root := t.TempDir()
	memoryRoot := filepath.Join(root, "memory")
	if err := os.Mkdir(memoryRoot, 0700); err != nil {
		t.Fatal(err)
	}
	return &Host{memoryRoot: memoryRoot, memoryLock: filepath.Join(root, "memory-file.lock")}
}

func TestOrdinaryFileHasNoNameAndIsCloseOnExec(t *testing.T) {
	host := testHost(t)
	file, err := host.backingFile("systrap-memory", true)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()
	var stat unix.Stat_t
	if err := unix.Fstat(int(file.Fd()), &stat); err != nil {
		t.Fatal(err)
	}
	if stat.Nlink != 0 || stat.Mode&0777 != 0600 {
		t.Fatalf("nlink=%d mode=%o", stat.Nlink, stat.Mode&0777)
	}
	flags, err := unix.FcntlInt(file.Fd(), unix.F_GETFD, 0)
	if err != nil || flags&unix.FD_CLOEXEC == 0 {
		t.Fatalf("CLOEXEC flags=%x err=%v", flags, err)
	}
	if err := file.Truncate(8192); err != nil {
		t.Fatal(err)
	}
	if _, err := file.WriteAt([]byte("still alive"), 4096); err != nil {
		t.Fatal(err)
	}
	entries, err := os.ReadDir(host.memoryRoot)
	if err != nil || len(entries) != 0 {
		t.Fatalf("named files=%v err=%v", entries, err)
	}
}

func TestNamedCleanupWaitsForCreatorAndKeepsOpenFiles(t *testing.T) {
	host := testHost(t)
	lock, err := unix.Open(host.memoryLock, unix.O_CREAT|unix.O_RDWR|unix.O_CLOEXEC, 0600)
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if lock >= 0 {
			_ = unix.Close(lock)
		}
	}()
	if err := unix.Flock(lock, unix.LOCK_EX); err != nil {
		t.Fatal(err)
	}
	residue := filepath.Join(host.memoryRoot, ".systrap-memory-active")
	unrelated := filepath.Join(host.memoryRoot, "another-cache")
	probe := filepath.Join(filepath.Dir(host.memoryRoot), "shared-probe-orphan.tmp")
	for _, path := range []string{residue, unrelated, probe} {
		if err := os.WriteFile(path, nil, 0600); err != nil {
			t.Fatal(err)
		}
	}
	type outcome struct {
		file *os.File
		err  error
	}
	ready := make(chan struct{})
	result := make(chan outcome, 1)
	go func() {
		close(ready)
		file, err := host.namedBackingFile("rosetta-sentry-memory")
		result <- outcome{file, err}
	}()
	<-ready
	select {
	case value := <-result:
		if value.file != nil {
			_ = value.file.Close()
		}
		t.Fatalf("creator did not wait for flock: %v", value.err)
	case <-time.After(100 * time.Millisecond):
	}
	if _, err := os.Stat(residue); err != nil {
		t.Fatalf("active creator was cleaned: %v", err)
	}
	if err := unix.Close(lock); err != nil {
		t.Fatal(err)
	}
	lock = -1
	value := <-result
	if value.err != nil {
		t.Fatal(value.err)
	}
	defer func() { _ = value.file.Close() }()
	for _, path := range []string{residue, probe} {
		if _, err := os.Stat(path); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("residue %s: %v", path, err)
		}
	}
	if _, err := os.Stat(unrelated); err != nil {
		t.Fatalf("unrelated cache deleted: %v", err)
	}
	if _, err := value.file.WriteAt([]byte("alive"), 0); err != nil {
		t.Fatal(err)
	}
	// Another creation sweeps both dirs, but the already unlinked FD stays valid.
	next, err := host.namedBackingFile("systrap-memory")
	if err != nil {
		t.Fatal(err)
	}
	_ = next.Close()
	bytes := make([]byte, 5)
	if _, err := value.file.ReadAt(bytes, 0); err != nil || string(bytes) != "alive" {
		t.Fatalf("live FD was changed: %q err=%v", bytes, err)
	}
}

func TestNamedCreationRefusesFailedCleanupAndHandlesConcurrency(t *testing.T) {
	host := testHost(t)
	blocked := filepath.Join(host.memoryRoot, ".systrap-memory-not-a-file")
	if err := os.Mkdir(blocked, 0700); err != nil {
		t.Fatal(err)
	}
	if file, err := host.namedBackingFile("systrap-memory"); file != nil || !errors.Is(err, unix.EISDIR) {
		if file != nil {
			_ = file.Close()
		}
		t.Fatalf("cleanup failure ignored: file=%v err=%v", file, err)
	}
	if err := os.Remove(blocked); err != nil {
		t.Fatal(err)
	}
	var workers sync.WaitGroup
	failures := make(chan error, 8)
	for worker := 0; worker < 8; worker++ {
		workers.Go(func() {
			for step := 0; step < 30; step++ {
				file, err := host.namedBackingFile("systrap-memory")
				if err != nil {
					failures <- err
					return
				}
				if _, err = file.WriteAt([]byte("data"), 0); err == nil {
					bytes := make([]byte, 4)
					_, err = file.ReadAt(bytes, 0)
					if err == nil && string(bytes) != "data" {
						err = errors.New("concurrent cleanup altered a live file")
					}
				}
				_ = file.Close()
				if err != nil {
					failures <- err
					return
				}
			}
		})
	}
	workers.Wait()
	close(failures)
	for err := range failures {
		t.Error(err)
	}
	entries, err := os.ReadDir(host.memoryRoot)
	if err != nil || len(entries) != 0 {
		t.Fatalf("leftover names=%v err=%v", entries, err)
	}
}
