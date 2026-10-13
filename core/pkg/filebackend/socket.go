//go:build linux || android

package filebackend

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/lisafs"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
)

type boundSocket struct {
	lisafs.BoundSocketFD
	fd int
}

func (s *boundSocket) FD() *lisafs.BoundSocketFD  { return &s.BoundSocketFD }
func (s *boundSocket) Close()                     { _ = unix.Close(s.fd) }
func (s *boundSocket) Listen(backlog int32) error { return unix.Listen(s.fd, int(backlog)) }

func (s *boundSocket) Accept() (int, string, error) {
	fd, _, err := unix.Accept4(s.fd, unix.O_NONBLOCK|unix.O_CLOEXEC)
	return fd, "", err // Host peer paths are not guest addresses.
}

func (c *controlFD) Connect(sockType uint32) (int, error) {
	if !c.config.HostUDS.AllowOpen() {
		return -1, unix.EPERM
	}
	if sockType != unix.SOCK_STREAM && sockType != unix.SOCK_DGRAM && sockType != unix.SOCK_SEQPACKET {
		return -1, unix.ENXIO
	}
	fd, err := unix.Socket(unix.AF_UNIX, int(sockType)|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return -1, err
	}
	err = c.file.access(false, unix.S_IWUSR, func() error {
		return unix.Connect(fd, &unix.SockaddrUnix{Name: c.file.fs.procPath(c.file.FD())})
	})
	if err != nil {
		_ = unix.Close(fd)
		return -1, err
	}
	return fd, nil
}

// Guest credentials are checked by the Sentry. Native calls retain the App
// identity; guest root is not a request to become host UID 0.
func (c *controlFD) ConnectWithCreds(sockType uint32, _ lisafs.UID, _ lisafs.GID) (int, error) {
	return c.Connect(sockType)
}

func (c *controlFD) BindAt(name string, sockType uint32, mode linux.FileMode, uid lisafs.UID, gid lisafs.GID) (*lisafs.ControlFD, lisafs.Statx, *lisafs.BoundSocketFD, int, error) {
	if !c.config.HostUDS.AllowCreate() {
		return nil, lisafs.Statx{}, nil, -1, unix.EPERM
	}
	if sockType != unix.SOCK_STREAM && sockType != unix.SOCK_DGRAM && sockType != unix.SOCK_SEQPACKET {
		return nil, lisafs.Statx{}, nil, -1, unix.ENXIO
	}
	listener, err := unix.Socket(unix.AF_UNIX, int(sockType)|unix.SOCK_NONBLOCK|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, lisafs.Statx{}, nil, -1, err
	}
	file, err := c.file.makeNode(name, linux.ModeSocket|mode, auth.KUID(uid), auth.KGID(gid), func(staged string) error {
		return unix.Bind(listener, &unix.SockaddrUnix{Name: c.file.fs.procPath(c.file.FD()) + "/" + staged})
	})
	if err != nil {
		_ = unix.Close(listener)
		return nil, lisafs.Statx{}, nil, -1, err
	}
	f := file.(*File)
	donated, err := unix.FcntlInt(uintptr(listener), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		f.Close()
		_ = unix.Close(listener)
		_ = c.file.UnlinkIfSame(name, f.id.dev, f.id.ino)
		return nil, lisafs.Statx{}, nil, -1, err
	}
	// The listener has a private, unexported path node. Deleting its public
	// filesystem name must not make upstream Listen/Accept reject the socket.
	privateFD, err := unix.FcntlInt(uintptr(f.FD()), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		f.Close()
		_ = unix.Close(listener)
		_ = unix.Close(donated)
		_ = c.file.UnlinkIfSame(name, f.id.dev, f.id.ino)
		return nil, lisafs.Statx{}, nil, -1, err
	}
	privateFile, err := c.file.fs.newFile(privateFD, f.readonly)
	if err != nil {
		f.Close()
		_ = unix.Close(listener)
		_ = unix.Close(donated)
		_ = c.file.UnlinkIfSame(name, f.id.dev, f.id.ino)
		return nil, lisafs.Statx{}, nil, -1, err
	}
	child, stat, err := c.child(f, name)
	if err != nil {
		privateFile.Close()
		_ = unix.Close(listener)
		_ = unix.Close(donated)
		_ = c.file.UnlinkIfSame(name, f.id.dev, f.id.ino)
		return nil, lisafs.Statx{}, nil, -1, err
	}
	node := &lisafs.Node{}
	node.InitLocked("listener", nil)
	private := &controlFD{file: privateFile, config: c.config}
	private.ControlFD.Init(c.Conn(), node, linux.ModeSocket, private)
	bound := &boundSocket{fd: listener}
	bound.BoundSocketFD.Init(private.FD(), bound)
	private.RemoveFromConn() // Only BoundSocketFD holds this private ControlFD.
	return child, stat, bound.FD(), donated, nil
}

var _ lisafs.BoundSocketFDImpl = (*boundSocket)(nil)
