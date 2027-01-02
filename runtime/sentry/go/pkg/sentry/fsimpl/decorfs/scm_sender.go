//go:build linux || android

package decorfs

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"os"
	"sync"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fdnotifier"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/eventfd"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/kernel/pipe"
	"gvisor.dev/gvisor/pkg/sentry/socket/control"
	"gvisor.dev/gvisor/pkg/sentry/socket/unix/transport"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/syserr"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	pipeBridgeChunkBytes = 32 * 1024
	// Exceeds pipe.atomicIOBytes (4096) so Pipe.ReadFrom never rejects a small
	// write with atomic ErrWouldBlock while partial capacity remains available.
	pipeBridgeWriteCount = 64 * 1024
	pipeBridgeIdleLimit  = 30 * time.Second
)

type hostFDExporter interface {
	ExportHostFD() (int, func(bool), error)
}

// hostRightsExporter bridges outgoing guest SCM_RIGHTS FDs over a host Unix
// socket without modifying gVisor's transport internals for each FD kind.
type hostRightsExporter struct{}

// +stateify savable
type hostPeerCreds struct {
	kuid auth.KUID
	kgid auth.KGID
}

func (c hostPeerCreds) Equals(other transport.CredentialsControlMessage) bool {
	o, ok := other.(hostPeerCreds)
	return ok && c == o
}

func (c hostPeerCreds) Credentials(t *kernel.Task) (kernel.ThreadID, auth.UID, auth.GID) {
	// The host peer lives outside the guest PID namespace, so pid is 0 while
	// uid/gid map into the receiver's user namespace.
	return 0, c.kuid.In(t.UserNamespace()).OrOverflow(), c.kgid.In(t.UserNamespace()).OrOverflow()
}

// hostUDSEndpoint wraps a decorfs host-uds=open SCMSender to enforce the
// non-blocking host eventfd import boundary and, when connected to a same-UID
// host service, expose the connecting task's guest UID/GID to SO_PASSCRED
// instead of gVisor's default nobody (65534) credentials.
//
// +stateify savable
type hostUDSEndpoint struct {
	*transport.SCMSender
	hasCreds bool
	creds    hostPeerCreds
}

func (e *hostUDSEndpoint) Recv(ctx context.Context, data [][]byte, args transport.RecvArgs) (transport.RecvOutput, bool, *syserr.Error) {
	out, notify, err := e.SCMSender.Recv(ctx, data, args)
	if err != nil {
		return out, notify, err
	}
	if rights, ok := out.Control.Rights.(*transport.SCMRights); ok {
		if rejectErr := validateImportedHostRights(rights.FDs); rejectErr != nil {
			out.Control.Release(ctx)
			log.Warningf("decorfs: rejecting imported host SCM_RIGHTS: %v", rejectErr)
			return transport.RecvOutput{}, false, syserr.ErrInvalidArgument
		}
	}
	if e.hasCreds && args.Creds && out.Control.Credentials == nil {
		out.Control.Credentials = e.creds
	}
	return out, notify, nil
}

var (
	hostAnonInodeDevOnce sync.Once
	hostAnonInodeDev     uint64
	hostAnonInodeDevOK   bool
)

func anonInodeDev() (uint64, bool) {
	hostAnonInodeDevOnce.Do(func() {
		efd, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
		if err != nil {
			return
		}
		defer func() { _ = unix.Close(efd) }()
		var st unix.Stat_t
		if err := unix.Fstat(efd, &st); err != nil {
			return
		}
		hostAnonInodeDev = st.Dev
		hostAnonInodeDevOK = true
	})
	return hostAnonInodeDev, hostAnonInodeDevOK
}

// validateImportedHostRights ensures that any imported host eventfd has
// O_NONBLOCK set. Upstream gVisor's eventfd.NewFromHost relies on non-blocking
// host eventfds; importing a blocking host eventfd would stall Sentry goroutines.
func validateImportedHostRights(fds []int) error {
	anonDev, haveAnonDev := anonInodeDev()
	for _, fd := range fds {
		var st unix.Stat_t
		if err := unix.Fstat(fd, &st); err != nil {
			continue
		}
		if linux.FileMode(st.Mode).FileType() != 0 {
			continue
		}
		if haveAnonDev && st.Dev != anonDev {
			continue
		}
		flags, err := unix.FcntlInt(uintptr(fd), unix.F_GETFL, 0)
		if err != nil {
			return fmt.Errorf("F_GETFL on imported anon_inode fd %d: %w", fd, err)
		}
		if flags&unix.O_NONBLOCK != 0 {
			continue
		}
		// Confirm whether this blocking anon_inode FD is an eventfd (or fail
		// closed if /proc/self/fd cannot be read, since host.NewFD maps all
		// anon_inodefs FDs to eventfd.NewFromHost).
		target, err := os.Readlink(fmt.Sprintf("/proc/self/fd/%d", fd))
		if err != nil || target == "anon_inode:[eventfd]" {
			return fmt.Errorf("blocking host eventfd (fd=%d, flags=%#x) requires EFD_NONBLOCK", fd, flags)
		}
	}
	return nil
}

func sameHostUIDPeerCreds(ctx context.Context, hostSockFD int) *hostPeerCreds {
	creds := auth.CredentialsFromContext(ctx)
	if creds == nil {
		return nil
	}
	ucred, err := unix.GetsockoptUcred(hostSockFD, unix.SOL_SOCKET, unix.SO_PEERCRED)
	if err != nil || ucred.Uid != uint32(os.Geteuid()) {
		return nil
	}
	return &hostPeerCreds{
		kuid: creds.EffectiveKUID,
		kgid: creds.EffectiveKGID,
	}
}

func (hostRightsExporter) PrepareRights(_ context.Context, rights transport.RightsControlMessage) error {
	rf, ok := rights.(*control.RightsFiles)
	if !ok {
		return nil
	}
	for _, file := range *rf {
		if _, err := tmpfs.PrepareHostMemFD(file); err != nil {
			return err
		}
		if efd, ok := file.Impl().(*eventfd.EventFileDescription); ok {
			if _, err := efd.HostFD(); err != nil {
				return err
			}
		}
	}
	return nil
}

func (hostRightsExporter) ExportRights(ctx context.Context, rights transport.RightsControlMessage) ([]int, func(bool), error) {
	if hostRights, ok := rights.(*transport.SCMRights); ok {
		return hostRights.FDs, nil, nil
	}
	rf, ok := rights.(*control.RightsFiles)
	if !ok {
		return nil, nil, linuxerr.EOPNOTSUPP
	}

	fds := make([]int, 0, len(*rf))
	var cleanups []func(bool)
	abort := func() {
		for i := len(cleanups) - 1; i >= 0; i-- {
			cleanups[i](false)
		}
	}

	for _, file := range *rf {
		fd, fin, err := exportGuestFileFD(ctx, file)
		if err != nil {
			abort()
			return nil, nil, err
		}
		fds = append(fds, fd)
		if fin != nil {
			cleanups = append(cleanups, fin)
		}
	}
	if len(cleanups) == 0 {
		return fds, nil, nil
	}
	return fds, func(sent bool) {
		for _, fn := range cleanups {
			fn(sent)
		}
	}, nil
}

func exportGuestFileFD(ctx context.Context, file *vfs.FileDescription) (int, func(bool), error) {
	if hostFD, ok := tmpfs.HostMemFD(file); ok {
		return hostFD, nil, nil
	}
	if efd, ok := file.Impl().(*eventfd.EventFileDescription); ok {
		hostFD, err := efd.HostFD()
		if err != nil {
			return -1, nil, err
		}
		return hostFD, nil, nil
	}
	if native, ok := file.Impl().(vfs.HostFDProvider); ok {
		if hostFD := native.HostFD(); hostFD >= 0 {
			return hostFD, nil, nil
		}
	}
	if exporter, ok := file.Impl().(hostFDExporter); ok {
		return exporter.ExportHostFD()
	}
	if pfd, ok := file.Impl().(*pipe.VFSPipeFD); ok {
		return exportGuestPipeFD(ctx, file, pfd)
	}
	return -1, nil, linuxerr.EOPNOTSUPP
}

func exportGuestPipeFD(ctx context.Context, file *vfs.FileDescription, pfd *pipe.VFSPipeFD) (int, func(bool), error) {
	readable := file.IsReadable()
	writable := file.IsWritable()
	// Named FIFOs opened O_RDWR have ambiguous bridge direction; reject cleanly.
	if readable == writable {
		return -1, nil, linuxerr.EINVAL
	}

	var pair [2]int
	if err := unix.Pipe2(pair[:], unix.O_NONBLOCK|unix.O_CLOEXEC); err != nil {
		return -1, nil, err
	}
	sendFD, localFD := pair[0], pair[1]
	if writable {
		sendFD, localFD = pair[1], pair[0]
	}

	supCtx := context.Background()
	if k := kernel.KernelFromContext(ctx); k != nil {
		supCtx = k.SupervisorContext()
	}
	finish := func(sent bool) {
		_ = unix.Close(sendFD)
		if !sent {
			_ = unix.Close(localFD)
			return
		}
		file.IncRef()
		if writable {
			go pumpHostToGuestPipe(supCtx, localFD, file, pfd)
		} else {
			go pumpGuestToHostPipe(supCtx, localFD, file, pfd)
		}
	}
	return sendFD, finish, nil
}

func pumpHostToGuestPipe(ctx context.Context, hostReadFD int, guestFile *vfs.FileDescription, guestPipe *pipe.VFSPipeFD) {
	defer guestFile.DecRef(ctx)

	var hostQ waiter.Queue
	if err := fdnotifier.AddFD(int32(hostReadFD), &hostQ); err != nil {
		_ = unix.Close(hostReadFD)
		return
	}
	defer func() {
		fdnotifier.RemoveFD(int32(hostReadFD))
		_ = unix.Close(hostReadFD)
	}()

	hostEntry, hostCh := waiter.NewChannelEntry(waiter.ReadableEvents | waiter.EventHUp | waiter.EventErr)
	hostQ.EventRegister(&hostEntry)
	defer hostQ.EventUnregister(&hostEntry)
	_ = fdnotifier.UpdateFD(int32(hostReadFD))

	guestErrEntry, guestErrCh := waiter.NewChannelEntry(waiter.EventErr)
	_ = guestPipe.EventRegister(&guestErrEntry)
	defer guestPipe.EventUnregister(&guestErrEntry)

	timer := time.NewTimer(pipeBridgeIdleLimit)
	defer timer.Stop()

	buf := make([]byte, pipeBridgeChunkBytes)
	for {
		n, err := unix.Read(hostReadFD, buf)
		if n > 0 {
			timer.Reset(pipeBridgeIdleLimit)
			if !writeAllToGuestPipe(ctx, guestPipe, buf[:n], timer) {
				return
			}
			continue
		}
		if err == nil {
			return
		}
		if err == unix.EINTR {
			continue
		}
		if err != unix.EAGAIN && err != unix.EWOULDBLOCK {
			return
		}
		if guestPipe.Readiness(waiter.EventErr)&waiter.EventErr != 0 {
			return
		}
		select {
		case <-hostCh:
		case <-guestErrCh:
			if guestPipe.Readiness(waiter.EventErr)&waiter.EventErr != 0 {
				return
			}
		case <-timer.C:
			return
		}
	}
}

func writeAllToGuestPipe(ctx context.Context, guestPipe *pipe.VFSPipeFD, pending []byte, timer *time.Timer) bool {
	var writeEntry waiter.Entry
	var writeCh <-chan struct{}
	registered := false
	defer func() {
		if registered {
			guestPipe.EventUnregister(&writeEntry)
		}
	}()

	for len(pending) > 0 {
		n, err := guestPipe.Pipe().ReadFrom(ctx, bytes.NewReader(pending), pipeBridgeWriteCount)
		if n > 0 {
			pending = pending[n:]
			timer.Reset(pipeBridgeIdleLimit)
			if len(pending) == 0 {
				return true
			}
			if errors.Is(err, io.EOF) {
				continue
			}
		}
		if errors.Is(err, linuxerr.ErrWouldBlock) {
			if !registered {
				writeEntry, writeCh = waiter.NewChannelEntry(waiter.WritableEvents | waiter.EventErr)
				_ = guestPipe.EventRegister(&writeEntry)
				registered = true
				continue
			}
			select {
			case <-writeCh:
			case <-timer.C:
				return false
			}
			continue
		}
		if err != nil {
			return false
		}
	}
	return true
}

func pumpGuestToHostPipe(ctx context.Context, hostWriteFD int, guestFile *vfs.FileDescription, guestPipe *pipe.VFSPipeFD) {
	defer guestFile.DecRef(ctx)

	var hostQ waiter.Queue
	if err := fdnotifier.AddFD(int32(hostWriteFD), &hostQ); err != nil {
		_ = unix.Close(hostWriteFD)
		return
	}
	defer func() {
		fdnotifier.RemoveFD(int32(hostWriteFD))
		_ = unix.Close(hostWriteFD)
	}()

	hostErrEntry, hostErrCh := waiter.NewChannelEntry(waiter.EventErr | waiter.EventHUp)
	hostQ.EventRegister(&hostErrEntry)
	defer hostQ.EventUnregister(&hostErrEntry)
	_ = fdnotifier.UpdateFD(int32(hostWriteFD))

	guestEntry, guestCh := waiter.NewChannelEntry(waiter.ReadableEvents | waiter.EventHUp)
	_ = guestPipe.EventRegister(&guestEntry)
	defer guestPipe.EventUnregister(&guestEntry)

	timer := time.NewTimer(pipeBridgeIdleLimit)
	defer timer.Stop()

	var buf bytes.Buffer
	buf.Grow(pipeBridgeChunkBytes)
	for {
		buf.Reset()
		n, err := guestPipe.Pipe().WriteTo(ctx, &buf, pipeBridgeChunkBytes, false)
		if n > 0 {
			timer.Reset(pipeBridgeIdleLimit)
			if !writeAllToHostPipe(hostWriteFD, &hostQ, buf.Bytes(), timer) {
				return
			}
			continue
		}
		if errors.Is(err, io.EOF) {
			return
		}
		if !errors.Is(err, linuxerr.ErrWouldBlock) {
			return
		}
		if fdnotifier.NonBlockingPoll(int32(hostWriteFD), waiter.EventErr|waiter.EventHUp) != 0 {
			return
		}
		select {
		case <-guestCh:
		case <-hostErrCh:
			if fdnotifier.NonBlockingPoll(int32(hostWriteFD), waiter.EventErr|waiter.EventHUp) != 0 {
				return
			}
		case <-timer.C:
			return
		}
	}
}

func writeAllToHostPipe(hostWriteFD int, hostQ *waiter.Queue, pending []byte, timer *time.Timer) bool {
	var writeEntry waiter.Entry
	var writeCh <-chan struct{}
	registered := false
	defer func() {
		if registered {
			hostQ.EventUnregister(&writeEntry)
			_ = fdnotifier.UpdateFD(int32(hostWriteFD))
		}
	}()

	for len(pending) > 0 {
		n, err := unix.Write(hostWriteFD, pending)
		if n > 0 {
			pending = pending[n:]
			timer.Reset(pipeBridgeIdleLimit)
			if len(pending) == 0 {
				return true
			}
		}
		if err == unix.EINTR {
			continue
		}
		if err == unix.EAGAIN || err == unix.EWOULDBLOCK {
			if !registered {
				writeEntry, writeCh = waiter.NewChannelEntry(waiter.WritableEvents | waiter.EventErr | waiter.EventHUp)
				hostQ.EventRegister(&writeEntry)
				_ = fdnotifier.UpdateFD(int32(hostWriteFD))
				registered = true
				if fdnotifier.NonBlockingPoll(int32(hostWriteFD), waiter.WritableEvents|waiter.EventErr|waiter.EventHUp) != 0 {
					continue
				}
			}
			select {
			case <-writeCh:
			case <-timer.C:
				return false
			}
			continue
		}
		if err != nil {
			return false
		}
	}
	return true
}
