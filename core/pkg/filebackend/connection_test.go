//go:build linux || android

package filebackend

import (
	"strconv"
	"testing"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/lisafs"
	"gvisor.dev/gvisor/pkg/unet"
	"gvisor.dev/gvisor/runsc/fsgofer"
)

func TestSocketAcceptSurvivesBothManagedNamesBeingUnlinked(t *testing.T) {
	for _, sockType := range []linux.SockType{linux.SOCK_STREAM, linux.SOCK_SEQPACKET} {
		t.Run(strconv.Itoa(int(sockType)), func(t *testing.T) {
			var f fixture
			f.open(t, t.TempDir(), t.TempDir())
			config := &fsgofer.Config{DonateMountPointFD: true}
			if err := config.HostUDS.Set("all"); err != nil {
				t.Fatal(err)
			}
			clientSock, serverSock, err := unet.SocketPair(false)
			if err != nil {
				t.Fatal(err)
			}
			server := lisafs.NewServer()
			conn, err := server.CreateConnection(serverSock, f.path, fsgofer.ConnectionOpts(false), f.fs.Connection(config, f.root))
			if err != nil {
				t.Fatal(err)
			}
			server.StartConnection(conn)
			client, rootInode, hostFD, err := lisafs.NewClient(clientSock)
			if err != nil {
				t.Fatal(err)
			}
			defer func() {
				client.Close()
				server.Wait()
				server.Destroy()
			}()
			_ = unix.Close(hostFD)
			ctx := context.Background()
			root := client.NewFD(rootInode.ControlFD)
			_, bound, err := root.BindAt(ctx, sockType, "socket", 0o600, 0, 0)
			if err != nil {
				t.Fatal(err)
			}
			defer bound.Close(ctx)
			if err := bound.Listen(ctx, 4); err != nil {
				t.Fatal(err)
			}
			original := f.lookup("socket")
			alias, err := f.convert(original, "socket", "alias")
			if err != nil {
				t.Fatal(err)
			}
			defer alias.Close()
			inode, err := root.Walk(ctx, "alias")
			if err != nil {
				t.Fatal(err)
			}
			control := client.NewFD(inode.ControlFD)
			connected, err := control.Connect(ctx, sockType, 0, 0)
			if err != nil {
				t.Fatal(err)
			}
			defer func() { _ = unix.Close(connected) }()
			for _, name := range []string{"socket", "alias"} {
				if err := root.UnlinkAt(ctx, name, 0); err != nil {
					t.Fatal(err)
				}
			}
			accepted, err := bound.Accept(ctx)
			if err != nil {
				t.Fatalf("accept after names removed: %v", err)
			}
			defer func() { _ = unix.Close(accepted) }()
			if _, err := unix.Write(connected, []byte("ping")); err != nil {
				t.Fatal(err)
			}
			var data [4]byte
			if n, err := unix.Read(accepted, data[:]); err != nil || n != len(data) || string(data[:]) != "ping" {
				t.Fatalf("connected socket lifetime: %q %d %v", data, n, err)
			}
		})
	}
}

func TestSocketFailureCleanupPreservesConcurrentReplacement(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	listener, err := unix.Socket(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(listener) }()
	created, err := f.root.makeNode("socket", linux.ModeSocket|0o600, 42, 43, func(name string) error {
		return unix.Bind(listener, &unix.SockaddrUnix{Name: f.fs.procPath(f.root.FD()) + "/" + name})
	})
	if err != nil {
		t.Fatal(err)
	}
	original := created.(*File)
	defer original.Close()
	if err := f.root.Rename("socket", f.root, "moved", 0); err != nil {
		t.Fatal(err)
	}
	replacement, fd, err := f.root.Create("socket", unix.O_RDWR, 0o600, 44, 45)
	if err != nil {
		t.Fatal(err)
	}
	defer replacement.Close()
	_ = unix.Close(fd)
	if err := f.root.UnlinkIfSame("socket", original.id.dev, original.id.ino); err != unix.ESTALE {
		t.Fatalf("replacement removed by cleanup: %v", err)
	}
	if current := f.lookup("socket"); current.id != replacement.(*File).id {
		t.Fatal("replacement identity changed")
	}
	if current := f.lookup("moved"); current.id != original.id {
		t.Fatal("original identity changed")
	}
	if err := f.root.UnlinkIfSame("socket", replacement.(*File).id.dev, replacement.(*File).id.ino); err != nil {
		t.Fatal(err)
	}
	alias, err := f.convert(original, "moved", "alias")
	if err != nil {
		t.Fatal(err)
	}
	alias.Close()
	if err := f.root.UnlinkIfSame("alias", original.id.dev, original.id.ino); err != nil {
		t.Fatal(err)
	}
	if stat := f.stat(original); stat.Nlink != 1 || stat.Uid != 42 || stat.Gid != 43 {
		t.Fatalf("managed cleanup damaged identity, count or attributes: %+v", stat)
	}
}
