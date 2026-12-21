//go:build !asl_mobile_assets

package assets

import (
	"bytes"
	"errors"
	"io/fs"
	"os"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/mountspec"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/erofs"
)

// Standalone builds embed core.erofs and must hand out a mappable memfd that
// gVisor's EROFS image reader opens directly with 16 KiB blocks.
func TestResourceImageFDMemfd(t *testing.T) {
	raw, err := New(nil).OpenImageFD(mountspec.CoreImageName)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(raw) }()

	mapping, err := unix.Mmap(raw, 0, len(packagedImage), unix.PROT_READ, unix.MAP_SHARED)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Munmap(mapping) }()
	if !bytes.Equal(mapping, packagedImage) {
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

	if fd, err := New(nil).OpenImageFD(mountspec.FeatureImageName("audio")); !errors.Is(err, fs.ErrNotExist) {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
		t.Fatalf("OpenImageFD(audio) err=%v, want fs.ErrNotExist", err)
	}
}

func TestNewEmbedNamedImages(t *testing.T) {
	audioName := mountspec.FeatureImageName("audio")
	extraPayload := []byte("synthetic-feature-image-bytes")
	res := NewEmbed(map[string][]byte{
		audioName: extraPayload,
	})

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

	if fd, err := res.OpenImageFD(mountspec.FeatureImageName("display")); !errors.Is(err, fs.ErrNotExist) {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
		t.Fatalf("OpenImageFD(display) err=%v, want fs.ErrNotExist", err)
	}
}
