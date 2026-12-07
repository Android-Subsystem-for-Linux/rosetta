//go:build linux || android

// Copyright 2020 The gVisor Authors.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

package decorfs

import (
	"errors"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/socket/unix/transport"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/syserr"
	"gvisor.dev/gvisor/pkg/waiter"
	"gvisor.dev/gvisor/runsc/config"
)

func (i *inode) isSocket() bool {
	return i.fileType() == linux.S_IFSOCK
}

func isSocketTypeSupported(sockType linux.SockType) bool {
	switch sockType {
	case unix.SOCK_STREAM, unix.SOCK_DGRAM, unix.SOCK_SEQPACKET:
		return true
	default:
		return false
	}
}

// endpoint is an decorfs-backed transport.BoundEndpoint.
//
// An endpoint's lifetime is the time between when filesystem.BoundEndpointAt()
// is called and either BoundEndpoint.BidirectionalConnect or
// BoundEndpoint.UnidirectionalConnect is called.
//
// +stateify savable
type endpoint struct {
	// dentry is the filesystem dentry which produced this endpoint. dentry is
	// not synthetic.
	dentry *dentry

	// path is the sentry path where this endpoint is bound.
	path string
}

// BidirectionalConnect implements BoundEndpoint.BidirectionalConnect.
func (e *endpoint) BidirectionalConnect(ctx context.Context, ce transport.ConnectingEndpoint, returnConnect func(transport.Receiver, transport.Sender)) *syserr.Error {
	// No lock ordering required as only the ConnectingEndpoint has a mutex.
	ce.Lock()

	// Check connecting state.
	if ce.Connected() {
		ce.Unlock()
		return syserr.ErrAlreadyConnected
	}
	if ce.ListeningLocked() {
		ce.Unlock()
		return syserr.ErrInvalidEndpointState
	}

	c, peerCreds, err := e.newSender(ctx, ce.Type(), ce.WaiterQueue())
	if err != nil {
		ce.Unlock()
		return err
	}

	var recv transport.Receiver = c
	var send transport.Sender = c
	if peerCreds != nil {
		ep := &hostPeerCredsEndpoint{SCMSender: c, creds: *peerCreds}
		recv = ep
		send = ep
	}
	returnConnect(recv, send)
	ce.Unlock()
	if err := c.Init(); err != nil {
		return syserr.FromError(err)
	}

	return nil
}

// UnidirectionalConnect implements
// transport.BoundEndpoint.UnidirectionalConnect.
func (e *endpoint) UnidirectionalConnect(ctx context.Context) (transport.Sender, *syserr.Error) {
	c, _, err := e.newSender(ctx, linux.SOCK_DGRAM, &waiter.Queue{})
	if err != nil {
		return nil, err
	}

	if err := c.Init(); err != nil {
		c.Release(ctx)
		c.Release(ctx)
		return nil, syserr.FromError(err)
	}

	// We don't need the receiver.
	c.CloseRecv()
	c.Release(ctx)

	return c, nil
}

func (e *endpoint) newSender(ctx context.Context, sockType linux.SockType, queue *waiter.Queue) (*transport.SCMSender, *hostPeerCreds, *syserr.Error) {
	e.dentry.inode.fs.renameMu.RLock()
	hostSockFD, err := e.dentry.inode.host.connect(sockType)
	e.dentry.inode.fs.renameMu.RUnlock()
	if err != nil {
		return nil, nil, syserr.FromError(err)
	}

	var peerCreds *hostPeerCreds
	if sockType != linux.SOCK_DGRAM {
		peerCreds = sameHostUIDPeerCreds(ctx, hostSockFD)
	}

	c, serr := transport.NewSCMSenderWithRights(hostSockFD, queue, e.path, hostRightsExporter{})
	if serr != nil {
		_ = unix.Close(hostSockFD)
		log.Warningf("NewSCMSenderWithRights failed: path=%q, err=%v", e.path, serr)
		return nil, nil, serr
	}
	return c, peerCreds, nil
}

// PrepareRights implements transport.RightsPreparer for connectionless sends.
func (e *endpoint) PrepareRights(ctx context.Context, rights transport.RightsControlMessage) error {
	return (hostRightsExporter{}).PrepareRights(ctx, rights)
}

// Release implements transport.BoundEndpoint.Release.
func (e *endpoint) Release(ctx context.Context) {
	e.dentry.DecRef(ctx)
}

// Passcred implements transport.BoundEndpoint.Passcred.
func (e *endpoint) Passcred() bool {
	return false
}

type hostBoundSocket struct {
	fd   int
	file *HostFile
}

func (s *hostBoundSocket) Close(ctx context.Context) {
	if s.fd >= 0 {
		_ = unix.Close(s.fd)
		s.fd = -1
	}
	if s.file != nil {
		s.file.Close()
		s.file = nil
	}
}

func (s *hostBoundSocket) NotificationFD() int32 { return int32(s.fd) }

func (s *hostBoundSocket) Listen(ctx context.Context, backlog int32) error {
	return unix.Listen(s.fd, int(backlog))
}

func (s *hostBoundSocket) Accept(ctx context.Context) (int, error) {
	fd, _, err := unix.Accept4(s.fd, unix.O_NONBLOCK|unix.O_CLOEXEC)
	return fd, err
}

func bindSocket(parent *HostFile, policy config.HostUDS, name string, sockType linux.SockType, mode linux.FileMode, uid auth.KUID, gid auth.KGID) (*HostFile, transport.BoundSocketFD, error) {
	file := parent
	if file == nil || !policy.AllowCreate() {
		return nil, nil, unix.EPERM
	}
	if !isSocketTypeSupported(sockType) {
		return nil, nil, unix.ENXIO
	}
	listener, err := unix.Socket(unix.AF_UNIX, int(sockType)|unix.SOCK_NONBLOCK|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, nil, err
	}
	created, err := file.makeNode(name, linux.ModeSocket|mode, uid, gid, func(staged string) error {
		return unix.Bind(listener, &unix.SockaddrUnix{Name: file.fs.procPath(file.FD()) + "/" + staged})
	})
	if err != nil {
		_ = unix.Close(listener)
		return nil, nil, err
	}
	child := created
	fail := func(cause error) (*HostFile, transport.BoundSocketFD, error) {
		child.Close()
		_ = unix.Close(listener)
		return nil, nil, errors.Join(cause, file.UnlinkIfSame(name, child.id.dev, child.id.ino))
	}
	privateFD, err := unix.FcntlInt(uintptr(child.FD()), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		return fail(err)
	}
	privateFile, err := file.fs.newFile(privateFD, child.readonly)
	if err != nil {
		return fail(err)
	}
	return child, &hostBoundSocket{fd: listener, file: privateFile}, nil
}

func connectSocket(file *HostFile, policy config.HostUDS, sockType linux.SockType) (int, error) {
	if file == nil || !policy.AllowOpen() {
		return -1, unix.EPERM
	}
	if !isSocketTypeSupported(sockType) {
		return -1, unix.ENXIO
	}
	fd, err := unix.Socket(unix.AF_UNIX, int(sockType)|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return -1, err
	}
	err = file.access(unix.S_IWUSR, func() error {
		return unix.Connect(fd, &unix.SockaddrUnix{Name: file.fs.procPath(file.FD())})
	})
	if err != nil {
		_ = unix.Close(fd)
		return -1, err
	}
	return fd, nil
}

// BoundEndpointAt implements vfs.FilesystemImpl.BoundEndpointAt.
func (fs *filesystem) BoundEndpointAt(ctx context.Context, rp *vfs.ResolvingPath, opts vfs.BoundEndpointOptions) (transport.BoundEndpoint, error) {
	var ds *[]*dentry
	fs.renameMu.RLock()
	defer fs.renameMuRUnlockAndCheckCaching(ctx, &ds)
	d, err := fs.resolveLocked(ctx, rp, &ds)
	if err != nil {
		return nil, err
	}
	if err := d.checkPermissions(rp.Credentials(), vfs.MayWrite); err != nil {
		return nil, err
	}
	if !d.inode.isSocket() {
		return nil, linuxerr.ECONNREFUSED
	}
	if d.inode.endpoint != nil {
		return d.inode.endpoint, nil
	}
	if !d.inode.isSynthetic() {
		d.IncRef()
		ds = appendDentry(ds, d)
		return &endpoint{
			dentry: d,
			path:   opts.Addr,
		}, nil
	}
	return nil, linuxerr.ECONNREFUSED
}
