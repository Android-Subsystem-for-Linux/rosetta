//go:build android && arm64

package sentry

import (
	"context"
	"flag"
	"os"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/boot"
	"golang.org/x/sys/unix"
)

// The standalone device test can direct its output to a synchronous result file.
var resultPath = flag.String("asl-test-output", "", "standalone device test output file")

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
		if err := service.Start(context.Background(), int64(fds[0]), int64(fds[1]), int64(fds[2])); err == nil {
			t.Fatal("拒绝的 Start 意外成功")
		}
		assertReceivedFDsClosed(t, fds)
	}
}

func TestExecBeforeStartOrInvalidRequestClosesIncomingStdio(t *testing.T) {
	for _, service := range []*Sentry{{}, {runtime: &boot.Runtime{}}} {
		fds := receivedFDs(t, 3)
		if _, err := service.Exec(context.Background(), "", []byte{0xff}, int64(fds[0]), int64(fds[1]), int64(fds[2])); err == nil {
			t.Fatal("无效 Exec 意外成功")
		}
		assertReceivedFDsClosed(t, fds)
	}
}

func TestRejectedStartSubcontainerClosesIncomingStdio(t *testing.T) {
	for _, service := range []*Sentry{{}, {runtime: &boot.Runtime{}}} {
		fds := receivedFDs(t, 3)
		if err := service.StartSubcontainer(context.Background(), "sub", int64(fds[0]), int64(fds[1]), int64(fds[2])); err == nil {
			t.Fatal("无效 StartSubcontainer 意外成功")
		}
		assertReceivedFDsClosed(t, fds)
	}
}

func TestCanceledCallsCloseIncomingStdio(t *testing.T) {
	canceled, cancel := context.WithCancel(context.Background())
	cancel()
	service := &Sentry{}
	fds := receivedFDs(t, 3)
	if err := service.Start(canceled, int64(fds[0]), int64(fds[1]), int64(fds[2])); err == nil {
		t.Fatal("已取消的 Start 意外成功")
	}
	assertReceivedFDsClosed(t, fds)

	fds = receivedFDs(t, 3)
	if _, err := service.Exec(canceled, "", nil, int64(fds[0]), int64(fds[1]), int64(fds[2])); err == nil {
		t.Fatal("已取消的 Exec 意外成功")
	}
	assertReceivedFDsClosed(t, fds)

	fds = receivedFDs(t, 3)
	if err := service.StartSubcontainer(canceled, "sub", int64(fds[0]), int64(fds[1]), int64(fds[2])); err == nil {
		t.Fatal("已取消的 StartSubcontainer 意外成功")
	}
	assertReceivedFDsClosed(t, fds)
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

func TestUpdateCACertsValidationAndPreStartCache(t *testing.T) {
	canceled, cancel := context.WithCancel(context.Background())
	cancel()
	pemA := []byte("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n")
	pemB := []byte("-----BEGIN CERTIFICATE-----\nBBBB\n-----END CERTIFICATE-----\n")

	service := &Sentry{}
	if err := service.UpdateCACerts(canceled, pemA); err == nil {
		t.Fatal("已取消的 UpdateCACerts 意外成功")
	}
	if err := service.UpdateCACerts(context.Background(), nil); err == nil {
		t.Fatal("空 PEM 的 UpdateCACerts 意外成功")
	}
	if err := service.UpdateCACerts(context.Background(), []byte("not-pem")); err == nil {
		t.Fatal("非法 PEM 的 UpdateCACerts 意外成功")
	}
	if err := service.UpdateCACerts(context.Background(), pemA); err != nil {
		t.Fatalf("首次 UpdateCACerts: %v", err)
	}
	if service.caCertsGen != 1 || string(service.caCertsPEM) != string(pemA) {
		t.Fatalf("caCerts state = (gen=%d, pem=%q)", service.caCertsGen, service.caCertsPEM)
	}
	if err := service.UpdateCACerts(context.Background(), pemA); err != nil {
		t.Fatalf("同内容 UpdateCACerts: %v", err)
	}
	if service.caCertsGen != 1 {
		t.Fatalf("同内容更新不应递增代次: gen=%d", service.caCertsGen)
	}
	if err := service.UpdateCACerts(context.Background(), pemB); err != nil {
		t.Fatalf("更新 UpdateCACerts: %v", err)
	}
	if service.caCertsGen != 2 || string(service.caCertsPEM) != string(pemB) {
		t.Fatalf("caCerts state after update = (gen=%d, pem=%q)", service.caCertsGen, service.caCertsPEM)
	}
}
