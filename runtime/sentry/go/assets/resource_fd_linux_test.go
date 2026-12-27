package assets

import (
	"bytes"
	"context"
	"errors"
	"io/fs"
	"math"
	"os"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/proxy"
	goerofs "github.com/erofs/go-erofs"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/erofs"
)

func buildSyntheticEROFS(t *testing.T, populate func(t *testing.T, w *goerofs.Writer)) []byte {
	t.Helper()
	outPath := filepath.Join(t.TempDir(), "core.erofs")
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
	if err := w.Mkdir("/opt", 0o555); err != nil {
		_ = outFile.Close()
		t.Fatal(err)
	}
	if populate != nil {
		populate(t, w)
	}
	if err := w.Close(); err != nil {
		_ = outFile.Close()
		t.Fatalf("goerofs.Close: %v", err)
	}
	if err := outFile.Close(); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(outPath)
	if err != nil {
		t.Fatal(err)
	}
	return data
}

// MemoryResources must hand out a mappable memfd slice through both Resources
// and ResourceManager/proxy.AssetFiles that gVisor's EROFS image reader opens
// directly with 16 KiB blocks.
func TestResourceImageFDMemfd(t *testing.T) {
	coreBytes := buildSyntheticEROFS(t, nil)
	mem := NewMemory(map[string][]byte{
		mountspec.CoreImageName: coreBytes,
	})
	mgr := New(mem)

	slice, err := mgr.OpenImage(mountspec.CoreImageName)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(slice.FD) }()
	if slice.Offset != 0 || slice.Length != int64(len(coreBytes)) {
		t.Fatalf("slice=(off=%d, len=%d), want (0, %d)", slice.Offset, slice.Length, len(coreBytes))
	}

	mapping, err := unix.Mmap(slice.FD, slice.Offset, int(slice.Length), unix.PROT_READ, unix.MAP_SHARED)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Munmap(mapping) }()
	if !bytes.Equal(mapping, coreBytes) {
		t.Fatalf("%s mapped contents differ", mountspec.CoreImageName)
	}

	dupFD, err := unix.FcntlInt(uintptr(slice.FD), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	img, err := erofs.OpenImage(os.NewFile(uintptr(dupFD), mountspec.CoreImageName))
	if err != nil {
		t.Fatalf("gvisor erofs.OpenImage: %v", err)
	}
	defer img.Close()
	if got := img.BaseOffset(); got != 0 {
		t.Fatalf("gvisor EROFS BaseOffset()=%d, want 0", got)
	}
	if got := img.BlockSize(); got != 16384 {
		t.Fatalf("gvisor EROFS BlockSize()=%d, want 16384", got)
	}

	if s, err := mgr.OpenImage(mountspec.FeatureImageName("audio")); !errors.Is(err, fs.ErrNotExist) {
		if s.FD >= 0 {
			_ = unix.Close(s.FD)
		}
		t.Fatalf("OpenImage(audio) err=%v, want fs.ErrNotExist", err)
	}

	if s, err := New(nil).OpenImage(mountspec.CoreImageName); !errors.Is(err, unix.EINVAL) {
		if s.FD >= 0 {
			_ = unix.Close(s.FD)
		}
		t.Fatalf("New(nil).OpenImage err=%v, want EINVAL", err)
	}
}

func TestOpenImageRangeNonZeroOffset(t *testing.T) {
	const prefixPad = 65536
	const suffixPad = 16384
	largePayload := bytes.Repeat([]byte("0123456789abcdef"), 2500) // 40000 bytes
	coreBytes := buildSyntheticEROFS(t, func(t *testing.T, w *goerofs.Writer) {
		f, err := w.Create("/opt/large.bin")
		if err != nil {
			t.Fatal(err)
		}
		if _, err := f.Write(largePayload); err != nil {
			_ = f.Close()
			t.Fatal(err)
		}
		if err := f.Close(); err != nil {
			t.Fatal(err)
		}
	})

	wrappedPath := filepath.Join(t.TempDir(), "wrapped.so")
	buf := make([]byte, 0, prefixPad+len(coreBytes)+suffixPad)
	buf = append(buf, bytes.Repeat([]byte{0xaa}, prefixPad)...)
	buf = append(buf, coreBytes...)
	buf = append(buf, bytes.Repeat([]byte{0xbb}, suffixPad)...)
	if err := os.WriteFile(wrappedPath, buf, 0o600); err != nil {
		t.Fatal(err)
	}

	f, err := os.Open(wrappedPath)
	if err != nil {
		t.Fatal(err)
	}
	img, err := erofs.OpenImageRange(f, prefixPad, int64(len(coreBytes)))
	if err != nil {
		_ = f.Close()
		t.Fatalf("OpenImageRange: %v", err)
	}
	defer img.Close()

	if got := img.BaseOffset(); got != prefixPad {
		t.Fatalf("BaseOffset()=%d, want %d", got, prefixPad)
	}
	if got := img.BlockSize(); got != 16384 {
		t.Fatalf("BlockSize()=%d, want 16384", got)
	}
	gotAll, err := img.BytesAt(0, uint64(len(coreBytes)))
	if err != nil || !bytes.Equal(gotAll, coreBytes) {
		t.Fatalf("BytesAt(0, %d) err=%v equal=%t", len(coreBytes), err, bytes.Equal(gotAll, coreBytes))
	}
	if _, err := img.BytesAt(uint64(len(coreBytes)), 1); err == nil {
		t.Fatal("BytesAt past configured size unexpectedly succeeded")
	}

	root, err := img.Inode(img.RootNid())
	if err != nil {
		t.Fatal(err)
	}
	optNid, err := root.Lookup("opt")
	if err != nil {
		t.Fatal(err)
	}
	optInode, err := img.Inode(optNid)
	if err != nil {
		t.Fatal(err)
	}
	fileNid, err := optInode.Lookup("large.bin")
	if err != nil {
		t.Fatal(err)
	}
	fileInode, err := img.Inode(fileNid)
	if err != nil {
		t.Fatal(err)
	}
	ext, err := fileInode.MapBlocks(0)
	if err != nil {
		t.Fatal(err)
	}
	gotFile, err := img.BytesAt(ext.ImageOff, uint64(len(largePayload)))
	if err != nil || !bytes.Equal(gotFile, largePayload) {
		t.Fatalf("file BytesAt err=%v equal=%t", err, bytes.Equal(gotFile, largePayload))
	}

	// Validate error paths keep caller ownership of the file descriptor.
	errFile, err := os.Open(wrappedPath)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = errFile.Close() }()
	fileSize := int64(len(buf))
	for _, tc := range []struct {
		name string
		off  int64
		size int64
	}{
		{name: "negative-off", off: -1, size: 0},
		{name: "negative-size", off: prefixPad, size: -1},
		{name: "unaligned-off", off: 4095, size: int64(len(coreBytes))},
		{name: "off-past-eof", off: fileSize + 65536, size: 0},
		{name: "range-past-eof", off: prefixPad, size: int64(len(coreBytes)) + suffixPad + 1},
		{name: "size-overflow", off: prefixPad, size: math.MaxInt64},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if bad, err := erofs.OpenImageRange(errFile, tc.off, tc.size); err == nil {
				bad.Close()
				t.Fatalf("OpenImageRange(%d, %d) unexpectedly succeeded", tc.off, tc.size)
			}
			if _, err := unix.FcntlInt(errFile.Fd(), unix.F_GETFD, 0); err != nil {
				t.Fatalf("caller file closed on error: %v", err)
			}
		})
	}
}

type stubAssetFiles struct {
	fn func(ctx context.Context, name string) (proxy.AssetSlice, error)
}

func (s stubAssetFiles) OpenAssetSlice(ctx context.Context, name string) (proxy.AssetSlice, error) {
	return s.fn(ctx, name)
}

func TestResourceManagerSliceValidation(t *testing.T) {
	makeFD := func(t *testing.T) int64 {
		t.Helper()
		fd, err := unix.MemfdCreate("asl-slice-validation", unix.MFD_CLOEXEC)
		if err != nil {
			t.Fatal(err)
		}
		return int64(fd)
	}
	assertClosed := func(t *testing.T, fd int64) {
		t.Helper()
		if _, err := unix.FcntlInt(uintptr(fd), unix.F_GETFD, 0); !errors.Is(err, unix.EBADF) {
			t.Fatalf("fd %d still open (err=%v), want EBADF", fd, err)
		}
	}

	t.Run("positive-errno-closes-fd", func(t *testing.T) {
		fd := makeFD(t)
		mgr := New(stubAssetFiles{fn: func(context.Context, string) (proxy.AssetSlice, error) {
			return proxy.AssetSlice{FD: fd, Errno: int64(unix.EACCES)}, nil
		}})
		if _, err := mgr.OpenImage(mountspec.CoreImageName); !errors.Is(err, unix.EACCES) {
			t.Fatalf("err=%v, want EACCES", err)
		}
		assertClosed(t, fd)
	})
	t.Run("negative-errno-closes-fd", func(t *testing.T) {
		fd := makeFD(t)
		mgr := New(stubAssetFiles{fn: func(context.Context, string) (proxy.AssetSlice, error) {
			return proxy.AssetSlice{FD: fd, Errno: -int64(unix.ENOENT)}, nil
		}})
		if _, err := mgr.OpenImage(mountspec.CoreImageName); !errors.Is(err, unix.ENOENT) {
			t.Fatalf("err=%v, want ENOENT", err)
		}
		assertClosed(t, fd)
	})
	t.Run("error-closes-fd", func(t *testing.T) {
		fd := makeFD(t)
		wantErr := errors.New("boom")
		mgr := New(stubAssetFiles{fn: func(context.Context, string) (proxy.AssetSlice, error) {
			return proxy.AssetSlice{FD: fd}, wantErr
		}})
		if _, err := mgr.OpenImage(mountspec.CoreImageName); !errors.Is(err, wantErr) {
			t.Fatalf("err=%v, want %v", err, wantErr)
		}
		assertClosed(t, fd)
	})
	t.Run("negative-offset-closes-fd", func(t *testing.T) {
		fd := makeFD(t)
		mgr := New(stubAssetFiles{fn: func(context.Context, string) (proxy.AssetSlice, error) {
			return proxy.AssetSlice{FD: fd, Offset: -1, Length: 4096}, nil
		}})
		if _, err := mgr.OpenImage(mountspec.CoreImageName); !errors.Is(err, unix.EINVAL) {
			t.Fatalf("err=%v, want EINVAL", err)
		}
		assertClosed(t, fd)
	})
	t.Run("negative-length-closes-fd", func(t *testing.T) {
		fd := makeFD(t)
		mgr := New(stubAssetFiles{fn: func(context.Context, string) (proxy.AssetSlice, error) {
			return proxy.AssetSlice{FD: fd, Offset: 0, Length: -1}, nil
		}})
		if _, err := mgr.OpenImage(mountspec.CoreImageName); !errors.Is(err, unix.EINVAL) {
			t.Fatalf("err=%v, want EINVAL", err)
		}
		assertClosed(t, fd)
	})
	t.Run("valid-slice", func(t *testing.T) {
		fd := makeFD(t)
		defer func() { _ = unix.Close(int(fd)) }()
		mgr := New(stubAssetFiles{fn: func(context.Context, string) (proxy.AssetSlice, error) {
			return proxy.AssetSlice{FD: fd, Offset: 65536, Length: 4096}, nil
		}})
		got, err := mgr.OpenImage(mountspec.CoreImageName)
		if err != nil {
			t.Fatal(err)
		}
		if got.FD != int(fd) || got.Offset != 65536 || got.Length != 4096 {
			t.Fatalf("got=%+v, want {FD:%d Offset:65536 Length:4096}", got, fd)
		}
	})
}

func TestNewMemoryNamedImages(t *testing.T) {
	coreBytes := buildSyntheticEROFS(t, nil)
	audioName := mountspec.FeatureImageName("audio")
	extraPayload := []byte("synthetic-feature-image-bytes")
	images := map[string][]byte{
		mountspec.CoreImageName: coreBytes,
		audioName:               extraPayload,
	}
	res := NewMemory(images)
	delete(images, audioName)

	coreSlice, err := res.OpenImage(mountspec.CoreImageName)
	if err != nil {
		t.Fatalf("OpenImage(%s): %v", mountspec.CoreImageName, err)
	}
	defer func() { _ = unix.Close(coreSlice.FD) }()

	audioSlice, err := res.OpenImage(audioName)
	if err != nil {
		t.Fatalf("OpenImage(%s): %v", audioName, err)
	}
	defer func() { _ = unix.Close(audioSlice.FD) }()
	if audioSlice.Offset != 0 || audioSlice.Length != int64(len(extraPayload)) {
		t.Fatalf("audio slice=(%d, %d), want (0, %d)", audioSlice.Offset, audioSlice.Length, len(extraPayload))
	}

	mapping, err := unix.Mmap(audioSlice.FD, audioSlice.Offset, int(audioSlice.Length), unix.PROT_READ, unix.MAP_SHARED)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Munmap(mapping) }()
	if !bytes.Equal(mapping, extraPayload) {
		t.Fatalf("%s mapped contents = %q, want %q", audioName, mapping, extraPayload)
	}

	if s, err := res.OpenImage(mountspec.FeatureImageName("graphics")); !errors.Is(err, fs.ErrNotExist) {
		if s.FD >= 0 {
			_ = unix.Close(s.FD)
		}
		t.Fatalf("OpenImage(graphics) err=%v, want fs.ErrNotExist", err)
	}
}
