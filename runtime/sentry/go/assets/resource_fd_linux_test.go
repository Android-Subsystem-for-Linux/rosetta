package assets

import (
	"bytes"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	goerofs "github.com/erofs/go-erofs"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/erofs"
)

func buildSyntheticEROFS(t *testing.T) []byte {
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

// MemoryResources must hand out a mappable memfd through both Resources and
// ResourceManager/proxy.AssetFiles that gVisor's EROFS image reader opens
// directly with 16 KiB blocks.
func TestResourceImageFDMemfd(t *testing.T) {
	coreBytes := buildSyntheticEROFS(t)
	mem := NewMemory(map[string][]byte{
		mountspec.CoreImageName: coreBytes,
	})
	mgr := New(mem)

	raw, err := mgr.OpenImageFD(mountspec.CoreImageName)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(raw) }()

	mapping, err := unix.Mmap(raw, 0, len(coreBytes), unix.PROT_READ, unix.MAP_SHARED)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Munmap(mapping) }()
	if !bytes.Equal(mapping, coreBytes) {
		t.Fatalf("%s mapped contents differ", mountspec.CoreImageName)
	}

	dupFD, err := unix.FcntlInt(uintptr(raw), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	img, err := erofs.OpenImage(os.NewFile(uintptr(dupFD), mountspec.CoreImageName))
	if err != nil {
		t.Fatalf("gvisor erofs.OpenImage: %v", err)
	}
	defer img.Close()
	if got := img.BlockSize(); got != 16384 {
		t.Fatalf("gvisor EROFS BlockSize()=%d, want 16384", got)
	}

	if fd, err := mgr.OpenImageFD(mountspec.FeatureImageName("audio")); !errors.Is(err, fs.ErrNotExist) {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
		t.Fatalf("OpenImageFD(audio) err=%v, want fs.ErrNotExist", err)
	}

	if fd, err := New(nil).OpenImageFD(mountspec.CoreImageName); !errors.Is(err, unix.EINVAL) {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
		t.Fatalf("New(nil).OpenImageFD err=%v, want EINVAL", err)
	}
}

func TestNewMemoryNamedImages(t *testing.T) {
	coreBytes := buildSyntheticEROFS(t)
	audioName := mountspec.FeatureImageName("audio")
	extraPayload := []byte("synthetic-feature-image-bytes")
	images := map[string][]byte{
		mountspec.CoreImageName: coreBytes,
		audioName:               extraPayload,
	}
	res := NewMemory(images)
	delete(images, audioName)

	coreFD, err := res.OpenImageFD(mountspec.CoreImageName)
	if err != nil {
		t.Fatalf("OpenImageFD(%s): %v", mountspec.CoreImageName, err)
	}
	defer func() { _ = unix.Close(coreFD) }()

	audioFD, err := res.OpenImageFD(audioName)
	if err != nil {
		t.Fatalf("OpenImageFD(%s): %v", audioName, err)
	}
	defer func() { _ = unix.Close(audioFD) }()

	mapping, err := unix.Mmap(audioFD, 0, len(extraPayload), unix.PROT_READ, unix.MAP_SHARED)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Munmap(mapping) }()
	if !bytes.Equal(mapping, extraPayload) {
		t.Fatalf("%s mapped contents = %q, want %q", audioName, mapping, extraPayload)
	}

	if fd, err := res.OpenImageFD(mountspec.FeatureImageName("graphics")); !errors.Is(err, fs.ErrNotExist) {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
		t.Fatalf("OpenImageFD(graphics) err=%v, want fs.ErrNotExist", err)
	}
}
