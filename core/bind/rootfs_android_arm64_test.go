//go:build android && arm64 && cgo

package bind

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"
	"github.com/LukeXeon/rosetta/core/pkg/filebackend"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
)

func TestPrepareRootfsPreservesOtherLinksAndTheirAttributes(t *testing.T) {
	data := t.TempDir()
	if err := os.Mkdir(filepath.Join(data, "files"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := PrepareRootfs(data, filepath.Join(data, "files", "rootfs"), []byte("old-payload")); err != nil {
		t.Fatal(err)
	}
	backend, err := filebackend.Open(data, assets.New())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = backend.Close() }()
	binPath := filepath.Join(data, "files", "rootfs", "bin")
	bin, err := backend.ResolveMount(binPath, false)
	if err != nil {
		t.Fatal(err)
	}
	defer bin.Close()
	original, err := bin.Lookup("busybox")
	if err != nil {
		t.Fatal(err)
	}
	defer original.Close()
	if _, err := original.SetStat(&linux.Statx{Mask: linux.STATX_UID | linux.STATX_GID, UID: 42, GID: 43}, true); err != nil {
		t.Fatal(err)
	}
	if err := original.SetXattr("user.kept", "original", 0); err != nil {
		t.Fatal(err)
	}
	alias, err := bin.Link(original, "alias")
	if err != nil {
		t.Fatal(err)
	}
	defer alias.Close()
	if err := PrepareRootfs(data, filepath.Join(data, "files", "rootfs"), []byte("new-payload")); err != nil {
		t.Fatal(err)
	}
	current, err := bin.Lookup("busybox")
	if err != nil {
		t.Fatal(err)
	}
	defer current.Close()
	var currentStat, aliasStat unix.Statx_t
	if err := current.Stat(current.FD(), &currentStat); err != nil {
		t.Fatal(err)
	}
	if err := alias.Stat(alias.FD(), &aliasStat); err != nil {
		t.Fatal(err)
	}
	if currentStat.Ino == aliasStat.Ino || currentStat.Uid != 0 || currentStat.Gid != 0 || aliasStat.Uid != 42 || aliasStat.Gid != 43 || aliasStat.Nlink != 1 {
		t.Fatalf("replacement/alias attributes disagree: %+v %+v", currentStat, aliasStat)
	}
	if value, err := alias.GetXattr("user.kept", 0); err != nil || value != "original" {
		t.Fatalf("alias attributes lost: %q %v", value, err)
	}
	if _, err := current.GetXattr("user.kept", 0); err != unix.ENODATA {
		t.Fatalf("new inode inherited old attributes: %v", err)
	}
	old, err := os.ReadFile(filepath.Join(binPath, "alias"))
	if err != nil || string(old) != "old-payload" {
		t.Fatalf("alias content lost: %q %v", old, err)
	}
	if err := PrepareRootfs(data, filepath.Join(data, "files", "rootfs"), []byte("new-payload")); err != nil {
		t.Fatal(err)
	}
	again, err := bin.Lookup("busybox")
	if err != nil {
		t.Fatal(err)
	}
	defer again.Close()
	var againStat unix.Statx_t
	if err := again.Stat(again.FD(), &againStat); err != nil {
		t.Fatal(err)
	}
	if againStat.Ino != currentStat.Ino {
		t.Fatal("unchanged fixture replaced its inode")
	}
}
