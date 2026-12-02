//go:build linux || android

package boot

import (
	"encoding/binary"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/eventfd"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/pipefs"
	"gvisor.dev/gvisor/pkg/sentry/socket/control"
	"gvisor.dev/gvisor/pkg/sentry/socket/unix/transport"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/syserr"
	"gvisor.dev/gvisor/pkg/usermem"
)

func TestHostSenderForwardsEventFD(t *testing.T) {
	runtime := newBootProbeRuntime(t, bootProbePlatform{}, t.TempDir(), false, assets.New(nil), t.TempDir())
	defer runtime.Close()
	ctx := runtime.Kernel.SupervisorContext()
	vfsObj := runtime.Kernel.VFS()

	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		t.Fatalf("socketpair: %v", err)
	}
	defer func() { _ = unix.Close(fds[1]) }()

	sender, serr := transport.NewHostSender(fds[0], "")
	if serr != nil {
		_ = unix.Close(fds[0])
		t.Fatalf("NewHostSender: %v", serr)
	}
	defer func() {
		sender.Release(ctx)
		sender.Release(ctx)
	}()

	// Guest-created eventfd is promoted to a host eventfd and forwarded via SCM_RIGHTS.
	efd, err := eventfd.New(ctx, vfsObj, 0, false, linux.O_NONBLOCK)
	if err != nil {
		t.Fatalf("eventfd.New: %v", err)
	}
	defer efd.DecRef(ctx)

	rights := control.RightsFiles{efd}
	payload := []byte("kumquat-fence")
	n, _, serr := sender.Send(ctx, [][]byte{payload}, transport.ControlMessages{Rights: &rights}, transport.Address{})
	if serr != nil || n != int64(len(payload)) {
		t.Fatalf("HostSender.Send(eventfd) = (%d, %v), want (%d, nil)", n, serr, len(payload))
	}

	buf := make([]byte, 64)
	oob := make([]byte, unix.CmsgSpace(4))
	rn, oobn, _, _, err := unix.Recvmsg(fds[1], buf, oob, 0)
	if err != nil {
		t.Fatalf("host recvmsg: %v", err)
	}
	if string(buf[:rn]) != string(payload) {
		t.Fatalf("host payload = %q, want %q", buf[:rn], payload)
	}
	cmsgs, err := unix.ParseSocketControlMessage(oob[:oobn])
	if err != nil || len(cmsgs) != 1 {
		t.Fatalf("ParseSocketControlMessage = (%v, %v)", cmsgs, err)
	}
	gotFDs, err := unix.ParseUnixRights(&cmsgs[0])
	if err != nil || len(gotFDs) != 1 {
		t.Fatalf("ParseUnixRights = (%v, %v)", gotFDs, err)
	}
	defer func() { _ = unix.Close(gotFDs[0]) }()

	// Host signals the received eventfd; guest reads the exact counter value.
	var signalBuf [8]byte
	binary.LittleEndian.PutUint64(signalBuf[:], 7)
	if _, err := unix.Write(gotFDs[0], signalBuf[:]); err != nil {
		t.Fatalf("host write eventfd: %v", err)
	}
	var readBuf [8]byte
	gn, err := efd.Read(ctx, usermem.BytesIOSequence(readBuf[:]), vfs.ReadOptions{})
	if err != nil || gn != 8 {
		t.Fatalf("guest eventfd.Read = (%d, %v), want (8, nil)", gn, err)
	}
	if got := binary.LittleEndian.Uint64(readBuf[:]); got != 7 {
		t.Fatalf("guest eventfd counter = %d, want 7", got)
	}

	// Non-eventfd descriptors remain rejected with EINVAL.
	rPipe, wPipe, err := pipefs.NewConnectedPipeFDs(ctx, runtime.Kernel.PipeMount(), 0)
	if err != nil {
		t.Fatalf("pipefs.NewConnectedPipeFDs: %v", err)
	}
	defer rPipe.DecRef(ctx)
	defer wPipe.DecRef(ctx)
	badRights := control.RightsFiles{rPipe}
	if _, _, serr := sender.Send(ctx, [][]byte{payload}, transport.ControlMessages{Rights: &badRights}, transport.Address{}); serr != syserr.ErrInvalidArgument {
		t.Fatalf("HostSender.Send(pipe) = %v, want EINVAL", serr)
	}
}
