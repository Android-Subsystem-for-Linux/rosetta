//go:build android && arm64

package sentry

import (
	"flag"
	"os"
	"testing"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	hostedhost "github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/host"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/boot"
	"golang.org/x/sys/unix"
)

// gomobile redirects stdout/stderr to asynchronous logcat pipes during init.
// The standalone device test explicitly requests a synchronous result file.
var resultPath = flag.String("rosetta-test-output", "", "standalone device test output file")

func TestMain(m *testing.M) {
	flag.Parse()
	var output *os.File
	if *resultPath != "" {
		var err error
		output, err = os.OpenFile(*resultPath, os.O_CREATE|os.O_TRUNC|os.O_WRONLY, 0600)
		if err != nil {
			panic(err)
		}
		if err = unix.Dup3(int(output.Fd()), 1, 0); err != nil {
			panic(err)
		}
		if err = unix.Dup3(int(output.Fd()), 2, 0); err != nil {
			panic(err)
		}
	}
	code := m.Run()
	if output != nil {
		_ = output.Sync()
		_ = output.Close()
	}
	os.Exit(code)
}

func receivedFDs(t *testing.T, count int) []int {
	t.Helper()
	fds := make([]int, 0, count)
	for range count {
		fd, err := unix.Open("/dev/null", unix.O_RDWR|unix.O_CLOEXEC, 0)
		if err != nil {
			closeFDs(fds)
			t.Fatal(err)
		}
		fds = append(fds, fd)
	}
	return fds
}

func assertReceivedFDsClosed(t *testing.T, fds []int) {
	t.Helper()
	for _, fd := range fds {
		if _, err := unix.FcntlInt(uintptr(fd), unix.F_GETFD, 0); err != unix.EBADF {
			t.Errorf("入向 FD %d 未关闭: %v", fd, err)
			_ = unix.Close(fd)
		}
	}
}

func TestRejectedStartClosesIncomingStdio(t *testing.T) {
	for _, service := range []*Sentry{{stopping: true}, {starting: true}, {runtime: &boot.Runtime{}}} {
		fds := receivedFDs(t, 3)
		if err := service.Start(int64(fds[0]), int64(fds[1]), int64(fds[2])); err == nil {
			t.Fatal("拒绝的 Start 意外成功")
		}
		assertReceivedFDsClosed(t, fds)
	}
}

func TestExecBeforeStartOrInvalidRequestClosesIncomingStdio(t *testing.T) {
	for _, service := range []*Sentry{{}, {runtime: &boot.Runtime{}}} {
		fds := receivedFDs(t, 3)
		if _, err := service.Exec("", []byte{0xff}, int64(fds[0]), int64(fds[1]), int64(fds[2])); err == nil {
			t.Fatal("无效 Exec 意外成功")
		}
		assertReceivedFDsClosed(t, fds)
	}
}

func TestRejectedStartSubcontainerClosesIncomingStdio(t *testing.T) {
	for _, service := range []*Sentry{{}, {runtime: &boot.Runtime{}}} {
		fds := receivedFDs(t, 3)
		if err := service.StartSubcontainer("sub", int64(fds[0]), int64(fds[1]), int64(fds[2]), nil); err == nil {
			t.Fatal("无效 StartSubcontainer 意外成功")
		}
		assertReceivedFDsClosed(t, fds)
	}
}

func TestStateSnapshotRemainsStable(t *testing.T) {
	service := &Sentry{
		containerID: "snapshot-container", status: hostedpb.ContainerStatus_CONTAINER_RUNNING, exitCode: 7,
		host: &hostedhost.Host{},
	}
	snapshot, err := service.State()
	if err != nil {
		t.Fatal(err)
	}
	service.mu.Lock()
	service.status, service.exitCode = hostedpb.ContainerStatus_CONTAINER_STOPPED, 9
	service.mu.Unlock()
	if snapshot.Status() != int64(hostedpb.ContainerStatus_CONTAINER_RUNNING) || snapshot.ExitCode() != 7 {
		t.Fatal("状态快照跟随实时状态改变或丢失字段")
	}
}

func TestDetachedStdioReadsEOFAndDiscardsOutput(t *testing.T) {
	stdio := [3]int{-1, -1, -1}
	if err := detachStdio(&stdio); err != nil {
		t.Fatal(err)
	}
	defer closeFDs(stdio[:])
	var stat unix.Stat_t
	for guest, fd := range stdio {
		if err := unix.Fstat(fd, &stat); err != nil || stat.Mode&unix.S_IFMT != unix.S_IFIFO {
			t.Fatalf("stdio %d 不是管道: mode=%#o err=%v", guest, stat.Mode, err)
		}
	}
	if n, err := unix.Read(stdio[0], make([]byte, 1)); n != 0 || err != nil {
		t.Fatalf("stdin 未读到 EOF: n=%d err=%v", n, err)
	}
	// More than the default pipe capacity: a blocking write returns only if
	// the reader keeps draining.
	data := make([]byte, 1<<20)
	for _, fd := range stdio[1:] {
		for written := 0; written < len(data); {
			n, err := unix.Write(fd, data[written:])
			if err != nil {
				t.Fatalf("写 FD %d: %v", fd, err)
			}
			written += n
		}
	}
}
