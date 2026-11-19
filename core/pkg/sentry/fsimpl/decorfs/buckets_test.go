//go:build linux || android

package decorfs

import (
	"bufio"
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

// bucketProcess uses independent open file descriptions in a genuine child
// process. The probe mode is deliberately nonblocking: its answer establishes
// kernel lock state without relying on how quickly a blocked child is scheduled.
type bucketProcess struct {
	t       testing.TB
	command *exec.Cmd
	input   io.WriteCloser
	output  *bufio.Reader
	stderr  bytes.Buffer
	trace   strings.Builder
	stopped bool
}

func (p *bucketProcess) start(t testing.TB, dataDir, mode string, indices ...uint8) {
	t.Helper()
	p.t = t
	executable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), time.Minute)
	t.Cleanup(cancel)
	p.command = exec.CommandContext(ctx, executable, "-test.run=^TestBucketLockSubprocess$", "-test.count=1")
	parts := make([]string, len(indices))
	for i, index := range indices {
		parts[i] = strconv.Itoa(int(index))
	}
	p.command.Env = append(os.Environ(), "DECORFS_BUCKET_CHILD="+mode,
		"DECORFS_BUCKET_DATA="+dataDir, "DECORFS_BUCKET_INDICES="+strings.Join(parts, ","))
	p.command.Stderr = &p.stderr
	p.input, err = p.command.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	output, err := p.command.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	p.output = bufio.NewReader(output)
	if err := p.command.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if !p.stopped {
			_ = p.command.Process.Kill()
			_ = p.command.Wait()
		}
		_ = p.input.Close()
	})
}

func (p *bucketProcess) expect(want string) {
	p.t.Helper()
	for {
		line, err := p.output.ReadString('\n')
		if err != nil {
			// Wait joins exec's stderr copier before inspecting its buffer.
			exit := p.command.Wait()
			p.stopped = true
			p.t.Fatalf("child before %q: %v; exit: %v; stdout: %s; stderr: %s", want, err, exit, p.trace.String(), p.stderr.String())
		}
		if strings.HasPrefix(line, "DECORFS_BUCKET ") {
			if got := strings.TrimSuffix(line, "\n"); got != "DECORFS_BUCKET "+want {
				p.t.Fatalf("child response: got %q, want %q", got, "DECORFS_BUCKET "+want)
			}
			return
		}
		_, _ = p.trace.WriteString(line)
	}
}

func (p *bucketProcess) release() {
	p.t.Helper()
	if _, err := io.WriteString(p.input, "release\n"); err != nil {
		p.t.Fatal(err)
	}
	p.wait(false)
}

func (p *bucketProcess) wait(killed bool) {
	p.t.Helper()
	err := p.command.Wait()
	p.stopped = true
	if killed {
		var exit *exec.ExitError
		if !errors.As(err, &exit) || exit.ProcessState.Success() {
			p.t.Fatalf("killed child exit: %v", err)
		}
	} else if err != nil {
		p.t.Fatalf("child exit: %v; stderr: %s", err, p.stderr.String())
	}
}

func (p *bucketProcess) kill() {
	p.t.Helper()
	if err := p.command.Process.Kill(); err != nil {
		p.t.Fatal(err)
	}
	p.wait(true)
}

func TestBucketLockSubprocess(t *testing.T) {
	mode := os.Getenv("DECORFS_BUCKET_CHILD")
	if mode == "" {
		return
	}
	fs := openBucketFilesystem(t, os.Getenv("DECORFS_BUCKET_DATA"))
	var indices []uint8
	for _, part := range strings.Split(os.Getenv("DECORFS_BUCKET_INDICES"), ",") {
		value, err := strconv.ParseUint(part, 10, 8)
		if err != nil {
			t.Fatal(err)
		}
		indices = append(indices, uint8(value))
	}
	announce := func(message string) {
		if _, err := fmt.Println("DECORFS_BUCKET " + message); err != nil {
			t.Fatal(err)
		}
	}
	if mode == "probe-sh" || mode == "probe-ex" {
		if len(indices) != 1 {
			t.Fatal("probe requires one bucket")
		}
		b := &fs.buckets[indices[0]]
		if err := b.open(); err != nil {
			t.Fatal(err)
		}
		operation := unix.LOCK_SH
		if mode == "probe-ex" {
			operation = unix.LOCK_EX
		}
		err := unix.Flock(int(b.file.Fd()), operation|unix.LOCK_NB)
		if err == unix.EWOULDBLOCK || err == unix.EAGAIN {
			announce("blocked")
			return
		}
		if err != nil {
			t.Fatal(err)
		}
		announce("available")
		if err := unix.Flock(int(b.file.Fd()), unix.LOCK_UN); err != nil {
			t.Fatal(err)
		}
		return
	}
	if mode != "hold-sh" && mode != "hold-ex" {
		t.Fatalf("unknown child mode: %q", mode)
	}
	announce("attempt")
	release, err := fs.acquireBuckets(mode == "hold-ex", indices...)
	if err != nil {
		t.Fatal(err)
	}
	defer release()
	announce("held")
	line, err := bufio.NewReader(os.Stdin).ReadString('\n')
	if err != nil || line != "release\n" {
		t.Fatalf("release command: %q, %v", line, err)
	}
}

func openBucketFilesystem(t testing.TB, dataDir string) *hostState {
	t.Helper()
	fs, err := openHostState(dataDir)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := fs.Close(); err != nil {
			t.Error(err)
		}
	})
	return fs
}

func probeBucketProcess(t testing.TB, dataDir string, index uint8, write, blocked bool) {
	t.Helper()
	mode, want := "probe-sh", "available"
	if write {
		mode = "probe-ex"
	}
	if blocked {
		want = "blocked"
	}
	var child bucketProcess
	child.start(t, dataDir, mode, index)
	child.expect(want)
	child.wait(false)
}

func TestBucketHashIsStableLittleEndian(t *testing.T) {
	for _, test := range []struct {
		id    fileID
		index uint8
	}{
		{fileID{dev: 0, ino: 0}, 101},
		{fileID{dev: 1, ino: 0}, 36},
		{fileID{dev: 0, ino: 1}, 68},
		{fileID{dev: 1, ino: 1}, 69},
		{fileID{dev: ^uint64(0), ino: ^uint64(0)}, 85},
		{fileID{dev: 0x0123456789abcdef, ino: 0xfedcba9876543210}, 229},
		{fileID{dev: 7, ino: 99}, 33},
	} {
		if got := test.id.bucket(); got != test.index {
			t.Errorf("bucket(%#v)=%d, want %d", test.id, got, test.index)
		}
	}
}

func TestBucketDirectoriesArePersistentAndDescriptorsLazy(t *testing.T) {
	data := t.TempDir()
	fs := openBucketFilesystem(t, data)
	entries, err := os.ReadDir(fs.linkRoot)
	if err != nil {
		t.Fatal(err)
	}
	if len(entries) != bucketCount+1 {
		t.Fatalf("private root entries: %d, want %d buckets plus the state page", len(entries), bucketCount+1)
	}
	identities := make([]unix.Stat_t, bucketCount)
	for i := 0; i < bucketCount; i++ {
		entry := entries[i]
		if want := fmt.Sprintf("%03d", i); entry.Name() != want || !entry.IsDir() {
			t.Fatalf("bucket %d: %q, want directory %q", i, entry.Name(), want)
		}
		if fs.buckets[i].file != nil {
			t.Fatalf("bucket %d opened during initialization", i)
		}
		if err := unix.Stat(fs.buckets[i].path, &identities[i]); err != nil {
			t.Fatal(err)
		}
	}
	for i := range fs.buckets {
		func() {
			unlock, err := fs.lockBuckets(false, uint8(i))
			if err != nil {
				t.Fatal(err)
			}
			defer unlock()
			fd := fs.buckets[i].file.Fd()
			flags, err := unix.FcntlInt(fd, unix.F_GETFL, 0)
			if err != nil {
				t.Fatal(err)
			}
			if flags&unix.O_ACCMODE != unix.O_RDONLY || flags&unix.O_DIRECTORY == 0 ||
				flags&unix.O_NOFOLLOW == 0 || flags&unix.O_PATH != 0 {
				t.Fatalf("bucket %d file flags: %#x", i, flags)
			}
			flags, err = unix.FcntlInt(fd, unix.F_GETFD, 0)
			if err != nil || flags&unix.FD_CLOEXEC == 0 {
				t.Fatalf("bucket %d FD flags: %#x, %v", i, flags, err)
			}
		}()
		contents, err := os.ReadDir(fs.buckets[i].path)
		if err != nil || len(contents) != 0 {
			t.Fatalf("bucket %d created lock files: %v, %v", i, contents, err)
		}
	}
	if err := fs.Close(); err != nil {
		t.Fatal(err)
	}
	reopened := openBucketFilesystem(t, data)
	for i, previous := range identities {
		var current unix.Stat_t
		if err := unix.Stat(reopened.buckets[i].path, &current); err != nil {
			t.Fatal(err)
		}
		if current.Dev != previous.Dev || current.Ino != previous.Ino {
			t.Fatalf("bucket %d inode changed across empty Close/Open", i)
		}
		if reopened.buckets[i].file != nil {
			t.Fatalf("bucket %d opened during reopen", i)
		}
	}
}

func TestBucketLocalReadersKeepOneSharedKernelLock(t *testing.T) {
	data := t.TempDir()
	fs := openBucketFilesystem(t, data)
	first, err := fs.lockBuckets(false, 42)
	if err != nil {
		t.Fatal(err)
	}
	firstActive := true
	defer func() {
		if firstActive {
			first()
		}
	}()
	second, err := fs.lockBuckets(false, 42)
	if err != nil {
		t.Fatal(err)
	}
	secondActive := true
	defer func() {
		if secondActive {
			second()
		}
	}()
	probeBucketProcess(t, data, 42, true, true)
	probeBucketProcess(t, data, 42, false, false)
	first()
	firstActive = false
	probeBucketProcess(t, data, 42, true, true)
	second()
	secondActive = false
	probeBucketProcess(t, data, 42, true, false)
}

func TestBucketIndependentProcessesAndExitRelease(t *testing.T) {
	data := t.TempDir()
	_ = openBucketFilesystem(t, data)
	var exclusive bucketProcess
	exclusive.start(t, data, "hold-ex", 41)
	exclusive.expect("attempt")
	exclusive.expect("held")
	probeBucketProcess(t, data, 41, true, true)
	probeBucketProcess(t, data, 41, false, true)
	exclusive.kill()
	probeBucketProcess(t, data, 41, true, false)

	var first, second bucketProcess
	first.start(t, data, "hold-sh", 41)
	first.expect("attempt")
	first.expect("held")
	second.start(t, data, "hold-sh", 41)
	second.expect("attempt")
	second.expect("held")
	probeBucketProcess(t, data, 41, true, true)
	first.release()
	probeBucketProcess(t, data, 41, true, true)
	second.kill()
	probeBucketProcess(t, data, 41, true, false)
}

func TestBucketOrderDeduplicatesCollisions(t *testing.T) {
	data := t.TempDir()
	fs := openBucketFilesystem(t, data)
	// Find two distinct inode identities hashing to one bucket. The complete
	// lock set must collapse them before taking a non-reentrant Mutex/flock.
	seen := make(map[uint8]fileID)
	var first, second fileID
	for ino := uint64(0); ; ino++ {
		id := fileID{dev: 7, ino: ino}
		if prior, ok := seen[id.bucket()]; ok {
			first, second = prior, id
			break
		}
		seen[id.bucket()] = id
	}
	if first == second {
		t.Fatal("collision must represent distinct inodes")
	}
	var collision bucketProcess
	collision.start(t, data, "hold-ex", first.bucket(), second.bucket())
	collision.expect("attempt")
	collision.expect("held")
	collision.release()

	// Hold a high-numbered bucket independently. An unsorted request must
	// acquire the lower bucket first, then wait on the higher bucket.
	high, err := unix.Open(fs.buckets[200].path, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(high) }()
	if err := unix.Flock(high, unix.LOCK_EX); err != nil {
		t.Fatal(err)
	}
	var ordered bucketProcess
	ordered.start(t, data, "hold-ex", 200, 5, 200, 5)
	ordered.expect("attempt")
	low, err := unix.Open(fs.buckets[5].path, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(low) }()
	deadline := time.Now().Add(5 * time.Second)
	for {
		err := unix.Flock(low, unix.LOCK_EX|unix.LOCK_NB)
		if err == unix.EWOULDBLOCK || err == unix.EAGAIN {
			break
		}
		if err != nil {
			t.Fatal(err)
		}
		if err := unix.Flock(low, unix.LOCK_UN); err != nil {
			t.Fatal(err)
		}
		if time.Now().After(deadline) {
			t.Fatal("unsorted request waited on the high bucket before locking the low bucket")
		}
		time.Sleep(time.Millisecond)
	}
	if err := unix.Flock(high, unix.LOCK_UN); err != nil {
		t.Fatal(err)
	}
	ordered.expect("held")
	ordered.release()
}

func TestBucketRootImportsDeletedFDWithoutAllBucketBarrier(t *testing.T) {
	fs := openBucketFilesystem(t, t.TempDir())
	path := filepath.Join(t.TempDir(), "unlinked")
	if err := os.WriteFile(path, []byte("still open"), 0o600); err != nil {
		t.Fatal(err)
	}
	fd, err := unix.Open(path, unix.O_PATH|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Remove(path); err != nil {
		_ = unix.Close(fd)
		t.Fatal(err)
	}
	file, err := fs.importRoot(fd, false)
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	imported := file
	opened := 0
	for i := range fs.buckets {
		if fs.buckets[i].file != nil {
			opened++
			if uint8(i) != imported.id.bucket() {
				t.Fatalf("Root opened unrelated bucket %d", i)
			}
		}
	}
	if opened != 1 {
		t.Fatalf("Root imported one fixed inode but opened %d bucket FDs", opened)
	}
}

func TestBucketCloseWaitsForActiveLeaseAndClosesDescriptors(t *testing.T) {
	fs := openBucketFilesystem(t, t.TempDir())
	unlock, err := fs.lockBuckets(false, 17)
	if err != nil {
		t.Fatal(err)
	}
	fd := fs.buckets[17].file.Fd()
	closing, closed := make(chan struct{}), make(chan error, 1)
	go func() {
		close(closing)
		closed <- fs.Close()
	}()
	<-closing
	select {
	case err := <-closed:
		unlock()
		t.Fatalf("Close completed while a lock lease was active: %v", err)
	case <-time.After(50 * time.Millisecond):
	}
	if _, err := unix.FcntlInt(fd, unix.F_GETFD, 0); err != nil {
		unlock()
		t.Fatalf("Close invalidated an active lock descriptor: %v", err)
	}
	unlock()
	select {
	case err := <-closed:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Close did not finish after the final lock lease ended")
	}
	if _, err := unix.FcntlInt(fd, unix.F_GETFD, 0); err != unix.EBADF {
		t.Fatalf("closed bucket FD remains usable: %v", err)
	}
	if unlock, err := fs.lockBuckets(false, 17); err != unix.EBADF {
		if err == nil {
			unlock()
		}
		t.Fatalf("closed hostState accepted a new lease: %v", err)
	}
}

func (fs *hostState) lockBuckets(write bool, indices ...uint8) (func(), error) {
	fs.lifetime.RLock()
	if fs.closed {
		fs.lifetime.RUnlock()
		return nil, unix.EBADF
	}
	release, err := fs.acquireBuckets(write, indices...)
	if err != nil {
		fs.lifetime.RUnlock()
		return nil, err
	}
	return func() { release(); fs.lifetime.RUnlock() }, nil
}
