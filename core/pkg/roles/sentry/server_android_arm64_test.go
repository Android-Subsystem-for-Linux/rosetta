//go:build android && arm64

package sentry

import (
	"errors"
	"flag"
	"os"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	hostedpb "github.com/LukeXeon/rosetta/core/api/rosetta/hosted"
	hostedhost "github.com/LukeXeon/rosetta/core/pkg/hosted/host"
	"github.com/LukeXeon/rosetta/core/pkg/hosted/proxy"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/boot"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/encoding/protowire"
	"google.golang.org/protobuf/proto"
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
		if _, err := service.Exec([]byte{0xff}, int64(fds[0]), int64(fds[1]), int64(fds[2])); err == nil {
			t.Fatal("无效 Exec 意外成功")
		}
		assertReceivedFDsClosed(t, fds)
	}
}

type blockingSession struct {
	entered chan struct{}
	release chan struct{}
	calls   atomic.Int32
}

func (*blockingSession) SpawnAddressSpace([]byte, int64, int64, int64) (proxy.AddressSpaceProxy, error) {
	return nil, errors.New("不应启动执行端")
}
func (*blockingSession) ContainerExited(int64) {}
func (session *blockingSession) SpawnGofer() (proxy.GoferProxy, error) {
	if session.calls.Add(1) == 1 {
		close(session.entered)
	}
	<-session.release
	return nil, errors.New("探针文件服务启动失败")
}

func TestConcurrentStartCreatesOnlyOneGofer(t *testing.T) {
	session := &blockingSession{entered: make(chan struct{}), release: make(chan struct{})}
	service := &Sentry{session: session}
	var releaseOnce sync.Once
	release := func() { releaseOnce.Do(func() { close(session.release) }) }
	defer release()
	first := receivedFDs(t, 3)
	done := make(chan error, 1)
	go func() { done <- service.Start(int64(first[0]), int64(first[1]), int64(first[2])) }()
	select {
	case <-session.entered:
	case <-time.After(5 * time.Second):
		t.Fatal("第一个 Start 未进入文件服务创建")
	}
	second := receivedFDs(t, 3)
	secondDone := make(chan error, 1)
	go func() { secondDone <- service.Start(int64(second[0]), int64(second[1]), int64(second[2])) }()
	select {
	case err := <-secondDone:
		if err == nil {
			t.Fatal("并发 Start 未被拒绝")
		}
	case <-time.After(5 * time.Second):
		t.Fatal("第二个 Start 没有立即拒绝并发创建")
	}
	assertReceivedFDsClosed(t, second)
	if session.calls.Load() != 1 {
		t.Fatal("并发 Start 创建了多个 gofer")
	}
	release()
	select {
	case err := <-done:
		if err == nil {
			t.Fatal("失败 gofer 意外使 Start 成功")
		}
	case <-time.After(5 * time.Second):
		t.Fatal("第一个 Start 未返回")
	}
	assertReceivedFDsClosed(t, first)
	if service.starting {
		t.Fatal("失败启动未归还启动状态")
	}
}

type mountReply []byte

func (reply mountReply) AttachMounts([]byte) ([]byte, error) { return []byte(reply), nil }

func mountMetadata(files ...bool) *hostedpb.MountBatchMetadata {
	metadata := &hostedpb.MountBatchMetadata{}
	for _, isFile := range files {
		metadata.Mounts = append(metadata.Mounts, &hostedpb.MountMetadata{IsFile: isFile})
	}
	return metadata
}

func encodedMountReply(t *testing.T, fds []int32, metadata *hostedpb.MountBatchMetadata) []byte {
	t.Helper()
	encoded, err := proto.Marshal(&hostedpb.LocalMountDelivery{Metadata: metadata, LocalFd: fds})
	if err != nil {
		t.Fatal(err)
	}
	return encoded
}

func TestInvalidMountReplyClosesTransferredFDs(t *testing.T) {
	service := &Sentry{sources: make([]*hostedpb.MountSource, 2)}
	for _, shape := range []string{"count", "metadata", "metadata-missing", "metadata-count", "negative", "duplicate", "envelope"} {
		fd := receivedFDs(t, 1)[0]
		fds := []int32{int32(fd), int32(fd)}
		metadata := mountMetadata(false, false)
		switch shape {
		case "count":
			fds = fds[:1]
		case "metadata", "metadata-missing":
			metadata = nil
		case "metadata-count":
			metadata = mountMetadata(false)
		case "negative":
			fds[1] = -1
		}
		reply := encodedMountReply(t, fds, metadata)
		if shape == "metadata" {
			reply = protowire.AppendTag(reply, 2, protowire.BytesType)
			reply = protowire.AppendBytes(reply, []byte{0xff})
		}
		if shape == "envelope" {
			reply = append(reply, 0xff)
		}
		if _, err := service.attachMounts(mountReply(reply)); err == nil {
			t.Errorf("%s 挂载回包未被拒绝", shape)
		}
		assertReceivedFDsClosed(t, []int{fd})
	}
}

func TestTruncatedNextMountFDClosesCompletedTransfer(t *testing.T) {
	service := &Sentry{sources: make([]*hostedpb.MountSource, 2)}
	fd := receivedFDs(t, 1)[0]
	reply := encodedMountReply(t, []int32{int32(fd)}, mountMetadata(false, false))
	// local_fd is unpacked: the first FD is complete before the next field fails.
	reply = protowire.AppendTag(reply, 1, protowire.VarintType)
	reply = append(reply, 0x80)
	if _, err := service.attachMounts(mountReply(reply)); err == nil {
		t.Error("截断的下一挂载 FD 字段未被拒绝")
	}
	assertReceivedFDsClosed(t, []int{fd})
}

func TestTruncatedMountMetadataClosesTransferredFDs(t *testing.T) {
	service := &Sentry{sources: make([]*hostedpb.MountSource, 2)}
	fds := receivedFDs(t, 2)
	reply := encodedMountReply(t, []int32{int32(fds[0]), int32(fds[1])}, mountMetadata(false, true))
	// Generated senders write the complete FD list before the nested metadata.
	reply = reply[:len(reply)-1]
	if _, err := service.attachMounts(mountReply(reply)); err == nil {
		t.Error("截断的 metadata 子消息未被拒绝")
	}
	assertReceivedFDsClosed(t, fds)
}

func TestValidMountReplyTransfersOwnershipToStageCaller(t *testing.T) {
	service := &Sentry{sources: make([]*hostedpb.MountSource, 2)}
	fds := receivedFDs(t, 2)
	defer closeFDs(fds)
	reply := encodedMountReply(t, []int32{int32(fds[0]), int32(fds[1])}, mountMetadata(false, true))
	mounts, err := service.attachMounts(mountReply(reply))
	if err != nil || len(mounts) != 2 {
		t.Fatalf("合法挂载回包失败: %v", err)
	}
	for index, fd := range fds {
		if mounts[index].FD != fd {
			t.Fatal("挂载 FD 被替换")
		}
		if mounts[index].IsFile != (index == 1) {
			t.Fatal("挂载 metadata 与 FD 顺序不一致")
		}
		if _, err := unix.FcntlInt(uintptr(fd), unix.F_GETFD, 0); err != nil {
			t.Fatalf("合法入向 FD 提前关闭: %v", err)
		}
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
	if snapshot.Status() != int64(hostedpb.ContainerStatus_CONTAINER_RUNNING) || snapshot.ExitCode() != 7 ||
		snapshot.ContainerID() != "snapshot-container" || snapshot.LogicalCapacity() != 0 {
		t.Fatal("状态快照跟随实时状态改变或丢失字段")
	}
}
