//go:build !asl_mobile_assets

package assets

import (
	"bytes"
	"os"
	"testing"

	coreassets "github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/assets"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/erofs"
)

// Standalone builds embed mnt.erofs and must hand out a mappable memfd that
// gVisor's EROFS image reader opens directly with 16 KiB blocks.
func TestResourceImageFDMemfd(t *testing.T) {
	raw, err := New(nil).OpenImageFD()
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
		t.Fatalf("%s mapped contents differ", coreassets.ImageName)
	}

	dupFD, err := unix.FcntlInt(uintptr(raw), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	img, err := erofs.OpenImage(os.NewFile(uintptr(dupFD), coreassets.ImageName))
	if err != nil {
		t.Fatalf("gvisor erofs.OpenImage: %v", err)
	}
	defer img.Close()
	if got := img.BlockSize(); got != 16384 {
		t.Fatalf("gvisor EROFS BlockSize()=%d, want 16384", got)
	}
}
