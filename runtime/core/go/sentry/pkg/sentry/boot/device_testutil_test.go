//go:build linux || android

package boot

import (
	"encoding/binary"
	"maps"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/fsimpl/decorfs"
	goerofs "github.com/erofs/go-erofs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	sentryunix "gvisor.dev/gvisor/pkg/sentry/socket/unix"
	"gvisor.dev/gvisor/pkg/sentry/socket/unix/transport"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func listenSeqpacket(t *testing.T, sockPath string) int {
	t.Helper()
	fd, err := unix.Socket(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		t.Fatalf("socket(AF_UNIX, SOCK_SEQPACKET): %v", err)
	}
	if err := unix.Bind(fd, &unix.SockaddrUnix{Name: sockPath}); err != nil {
		_ = unix.Close(fd)
		t.Fatalf("bind(%s): %v", sockPath, err)
	}
	if err := unix.Listen(fd, 4); err != nil {
		_ = unix.Close(fd)
		t.Fatalf("listen(%s): %v", sockPath, err)
	}
	return fd
}

func startSeqpacketMockServer(t *testing.T, sockPath string, serveConn func(fd int)) {
	t.Helper()
	listenFD := listenSeqpacket(t, sockPath)
	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		for {
			cfd, _, err := unix.Accept4(listenFD, unix.SOCK_CLOEXEC)
			if err != nil {
				return
			}
			wg.Add(1)
			go func(connFD int) {
				defer wg.Done()
				defer func() { _ = unix.Close(connFD) }()
				serveConn(connFD)
			}(cfd)
		}
	}()
	t.Cleanup(func() {
		_ = unix.Shutdown(listenFD, unix.SHUT_RDWR)
		_ = unix.Close(listenFD)
		wg.Wait()
	})
}

func recvSeqpacketMsg(fd int, buf, oob []byte) (int, []int, error) {
	n, oobn, _, _, err := unix.Recvmsg(fd, buf, oob, unix.MSG_CMSG_CLOEXEC)
	if err != nil || n == 0 {
		return n, nil, err
	}
	var rfds []int
	if oobn > 0 {
		if cmsgs, cerr := unix.ParseSocketControlMessage(oob[:oobn]); cerr == nil {
			for _, cm := range cmsgs {
				if fds, rerr := unix.ParseUnixRights(&cm); rerr == nil {
					rfds = append(rfds, fds...)
				}
			}
		}
	}
	return n, rfds, nil
}

func stageTestRuntime(
	t *testing.T,
	name string,
	annotations map[string]string,
	mounts []specs.Mount,
	binds []decorfs.MountOptions,
) (*Runtime, context.Context, vfs.VirtualDentry, *kernel.Task) {
	t.Helper()
	rootfs := t.TempDir()
	spec := &specs.Spec{
		Version:     "1.0.2",
		Root:        &specs.Root{Path: rootfs},
		Process:     &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
		Annotations: annotations,
		Mounts:      mounts,
	}
	r, err := New(bootProbePlatform{}, spec, 1, nil, testCoreWithFeaturesResources(t, testFeatureImages(t)), t.TempDir(), Sources{
		Root:  []decorfs.MountOptions{{Source: rootfs}},
		Binds: binds,
	})
	if err != nil {
		t.Fatalf("boot.New: %v", err)
	}
	t.Cleanup(r.Close)
	if err := r.Stage(name, bootProbeStdio(t)); err != nil {
		t.Fatalf("Stage: %v", err)
	}
	ctx := r.Kernel.SupervisorContext()
	root := r.rootMount.Root(ctx)
	t.Cleanup(func() { root.DecRef(ctx) })
	task := newVirtgpuTestTask(t, r, ctx, root)
	return r, ctx, root, task
}

func connectHostStreamUDS(
	t *testing.T,
	name, sockName, guestMountDir string,
	extraAnnotations map[string]string,
	extraMounts []specs.Mount,
) (*Runtime, context.Context, vfs.VirtualDentry, *kernel.Task, *sentryunix.Socket, int) {
	t.Helper()
	hostSockDir := t.TempDir()
	hostSockPath := filepath.Join(hostSockDir, sockName)

	listenFD, err := unix.Socket(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC|unix.SOCK_NONBLOCK, 0)
	if err != nil {
		t.Fatalf("host socket: %v", err)
	}
	t.Cleanup(func() { _ = unix.Close(listenFD) })
	if err := unix.Bind(listenFD, &unix.SockaddrUnix{Name: hostSockPath}); err != nil {
		t.Fatalf("host bind: %v", err)
	}
	if err := unix.Listen(listenFD, 4); err != nil {
		t.Fatalf("host listen: %v", err)
	}
	if err := os.Chmod(hostSockPath, 0o666); err != nil {
		t.Fatalf("chmod socket: %v", err)
	}

	annotations := map[string]string{"dev.gvisor.flag.host-uds": "open"}
	maps.Copy(annotations, extraAnnotations)
	mounts := append([]specs.Mount{}, extraMounts...)
	mounts = append(mounts, specs.Mount{
		Destination: guestMountDir,
		Type:        "bind",
		Source:      hostSockDir,
		Options:     []string{"bind", "ro"},
	})
	r, ctx, root, task := stageTestRuntime(t, name, annotations, mounts, []decorfs.MountOptions{
		{Source: hostSockDir, ReadOnly: true, HostUDS: "open"},
	})

	ep := transport.NewConnectioned(task, linux.SOCK_STREAM, r.Kernel)
	sockFD, serr := sentryunix.NewSockfsFile(task, ep, linux.SOCK_STREAM)
	if serr != nil {
		t.Fatalf("NewSockfsFile: %v", serr)
	}
	t.Cleanup(func() { sockFD.DecRef(task) })
	sock := sockFD.Impl().(*sentryunix.Socket)

	var sa [110]byte
	binary.LittleEndian.PutUint16(sa[0:2], linux.AF_UNIX)
	guestSockPath := guestMountDir + "/" + sockName
	copy(sa[2:], guestSockPath)
	if serr := sock.Connect(task, sa[:2+len(guestSockPath)+1], true); serr != nil {
		t.Fatalf("guest Connect: %v", serr)
	}

	var hostConnFD int
	deadline := time.Now().Add(3 * time.Second)
	for {
		fd, _, err := unix.Accept4(listenFD, unix.SOCK_CLOEXEC|unix.SOCK_NONBLOCK)
		if err == unix.EAGAIN || err == unix.EWOULDBLOCK {
			if time.Now().After(deadline) {
				t.Fatal("timed out waiting for host accept")
			}
			time.Sleep(5 * time.Millisecond)
			continue
		}
		if err != nil {
			t.Fatalf("host accept: %v", err)
		}
		hostConnFD = fd
		break
	}
	t.Cleanup(func() { _ = unix.Close(hostConnFD) })
	return r, ctx, root, task, sock, hostConnFD
}

var (
	testCoreImageOnce sync.Once
	testCoreImageData []byte
	testCoreImageErr  error
)

func buildSyntheticCoreEROFS() ([]byte, error) {
	dir, err := os.MkdirTemp("", "boot-test-core-erofs-*")
	if err != nil {
		return nil, err
	}
	defer func() { _ = os.RemoveAll(dir) }()

	outPath := filepath.Join(dir, "core.erofs")
	outFile, err := os.Create(outPath)
	if err != nil {
		return nil, err
	}
	w := goerofs.Create(outFile,
		goerofs.WithBlockSize(16384),
		goerofs.WithBuildTime(0, 0),
		goerofs.WithTempDir(dir),
	)
	if err := populateSyntheticCoreEROFS(w); err != nil {
		_ = outFile.Close()
		return nil, err
	}
	if err := w.Close(); err != nil {
		_ = outFile.Close()
		return nil, err
	}
	if err := outFile.Close(); err != nil {
		return nil, err
	}
	return os.ReadFile(outPath)
}

func minimalStaticARM64ELF() []byte {
	const (
		elfHeaderSize = 64
		phdrSize      = 56
		loadAddr      = 0x400000
		entryOffset   = 0x100
		pageSize      = 4096
	)
	buf := make([]byte, pageSize)
	copy(buf[0:4], "\x7fELF")
	buf[4] = 2 // ELFCLASS64
	buf[5] = 1 // ELFDATA2LSB
	buf[6] = 1 // EV_CURRENT
	binary.LittleEndian.PutUint16(buf[16:18], 2)   // ET_EXEC
	binary.LittleEndian.PutUint16(buf[18:20], 183) // EM_AARCH64
	binary.LittleEndian.PutUint32(buf[20:24], 1)   // EV_CURRENT
	binary.LittleEndian.PutUint64(buf[24:32], loadAddr+entryOffset)
	binary.LittleEndian.PutUint64(buf[32:40], elfHeaderSize)
	binary.LittleEndian.PutUint16(buf[52:54], elfHeaderSize)
	binary.LittleEndian.PutUint16(buf[54:56], phdrSize)
	binary.LittleEndian.PutUint16(buf[56:58], 1) // e_phnum

	ph := buf[elfHeaderSize : elfHeaderSize+phdrSize]
	binary.LittleEndian.PutUint32(ph[0:4], 1) // PT_LOAD
	binary.LittleEndian.PutUint32(ph[4:8], 5) // PF_R | PF_X
	binary.LittleEndian.PutUint64(ph[8:16], 0)
	binary.LittleEndian.PutUint64(ph[16:24], loadAddr)
	binary.LittleEndian.PutUint64(ph[24:32], loadAddr)
	binary.LittleEndian.PutUint64(ph[32:40], pageSize)
	binary.LittleEndian.PutUint64(ph[40:48], pageSize)
	binary.LittleEndian.PutUint64(ph[48:56], pageSize)

	binary.LittleEndian.PutUint32(buf[entryOffset:entryOffset+4], 0xd65f03c0) // ret
	return buf
}

func populateSyntheticCoreEROFS(w *goerofs.Writer) error {
	if err := w.Chmod("/", 0o555); err != nil {
		return err
	}
	for _, sub := range []string{"/opt", "/opt/glibc", "/opt/init", "/opt/xta64"} {
		if err := w.Mkdir(sub, 0o555); err != nil {
			return err
		}
	}
	stubELF := minimalStaticARM64ELF()
	for _, path := range []string{"/opt/init/tini", "/opt/xta64/boot"} {
		f, err := w.Create(path)
		if err != nil {
			return err
		}
		if _, err := f.Write(stubELF); err != nil {
			_ = f.Close()
			return err
		}
		if err := f.Close(); err != nil {
			return err
		}
		if err := w.Chmod(path, 0o555); err != nil {
			return err
		}
	}
	return nil
}

func testCoreImageBytes(t testing.TB) []byte {
	t.Helper()
	testCoreImageOnce.Do(func() {
		testCoreImageData, testCoreImageErr = buildSyntheticCoreEROFS()
	})
	if testCoreImageErr != nil {
		t.Fatalf("build synthetic core.erofs: %v", testCoreImageErr)
	}
	return testCoreImageData
}

func testCoreResources(t testing.TB) assets.Resources {
	t.Helper()
	return assets.NewMemory(map[string][]byte{
		mountspec.CoreImageName: testCoreImageBytes(t),
	})
}

func testCoreWithFeaturesResources(t testing.TB, extra map[string][]byte) assets.Resources {
	t.Helper()
	images := make(map[string][]byte, len(extra)+1)
	images[mountspec.CoreImageName] = testCoreImageBytes(t)
	maps.Copy(images, extra)
	return assets.NewMemory(images)
}

func buildTestEROFSBytes(t *testing.T, populate func(t *testing.T, w *goerofs.Writer)) []byte {
	t.Helper()
	outPath := filepath.Join(t.TempDir(), "feature.erofs")
	outFile, err := os.Create(outPath)
	if err != nil {
		t.Fatal(err)
	}
	w := goerofs.Create(outFile,
		goerofs.WithBlockSize(16384),
		goerofs.WithBuildTime(0, 0),
		goerofs.WithTempDir(t.TempDir()),
	)
	if err := w.Chmod("/", 0o555); err != nil {
		_ = outFile.Close()
		t.Fatal(err)
	}
	populate(t, w)
	if err := w.Close(); err != nil {
		_ = outFile.Close()
		t.Fatalf("goerofs.Close: %v", err)
	}
	if err := outFile.Close(); err != nil {
		t.Fatal(err)
	}
	raw, err := os.ReadFile(outPath)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}

func testFeatureImages(t *testing.T) map[string][]byte {
	t.Helper()
	return map[string][]byte{
		mountspec.FeatureImageName("display"): buildTestEROFSBytes(t, func(t *testing.T, w *goerofs.Writer) {
			if err := w.Mkdir("/lib", 0o555); err != nil {
				t.Fatal(err)
			}
			writeEROFSFile(t, w, "/lib/display-marker", "display-ok", 0o444)
		}),
		mountspec.FeatureImageName("codec"): buildTestEROFSBytes(t, func(t *testing.T, w *goerofs.Writer) {
			if err := w.Mkdir("/lib", 0o555); err != nil {
				t.Fatal(err)
			}
			if err := w.Mkdir("/lib/dri", 0o555); err != nil {
				t.Fatal(err)
			}
			writeEROFSFile(t, w, "/lib/dri/libasl.codec.vaapi.so", "codec-ok", 0o555)
			if err := w.Symlink("libasl.codec.vaapi.so", "/lib/dri/asl_drv_video.so"); err != nil {
				t.Fatal(err)
			}
		}),
		mountspec.FeatureImageName("audio"): buildTestEROFSBytes(t, func(t *testing.T, w *goerofs.Writer) {
			if err := w.Mkdir("/alsa", 0o555); err != nil {
				t.Fatal(err)
			}
			writeEROFSFile(t, w, "/alsa/pulse.conf", "audio-ok", 0o444)
		}),
		mountspec.FeatureImageName("inference"): buildTestEROFSBytes(t, func(t *testing.T, w *goerofs.Writer) {
			writeEROFSFile(t, w, "/AGENTS.md", "inference-ok", 0o444)
			if err := w.Symlink("AGENTS.md", "/CLAUDE.md"); err != nil {
				t.Fatal(err)
			}
			if err := w.Symlink("AGENTS.md", "/README.md"); err != nil {
				t.Fatal(err)
			}
		}),
	}
}
