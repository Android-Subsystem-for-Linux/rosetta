//go:build android && arm64 && cgo

package bind

import (
	"bytes"
	"errors"
	"io"
	"os"
	"path/filepath"

	"github.com/LukeXeon/rosetta/core/assets"
	"github.com/LukeXeon/rosetta/core/pkg/filebackend"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
)

// PrepareRootfs prepares the existing APK-supplied test fixture through the
// shared file backend. The APK remains the source of its BusyBox payload.
func PrepareRootfs(dataDir, rootDir string, busybox []byte) error {
	return (&rootfs{dataDir: dataDir, path: rootDir, busybox: busybox}).prepare()
}

type rootfs struct {
	dataDir string
	path    string
	busybox []byte
}

func (r *rootfs) prepare() (result error) {
	if len(r.busybox) == 0 || !filepath.IsAbs(r.path) {
		return unix.EINVAL
	}
	backend, err := filebackend.Open(r.dataDir, assets.New())
	if err != nil {
		return err
	}
	defer func() { result = errors.Join(result, backend.Close()) }()
	files, err := backend.ResolveMount(filepath.Dir(r.path), false)
	if err != nil {
		return err
	}
	defer files.Close()
	root, err := r.directory(files, filepath.Base(r.path))
	if err != nil {
		return err
	}
	defer root.Close()
	bin, err := r.directory(root, "bin")
	if err != nil {
		return err
	}
	defer bin.Close()
	if err := r.content(bin, "busybox", r.busybox, 0o755); err != nil {
		return err
	}
	for _, name := range []string{"etc", "proc", "sys", "dev", "tmp"} {
		directory, err := r.directory(root, name)
		if err != nil {
			return err
		}
		if name == "dev" {
			pts, err := r.directory(directory, "pts")
			if err != nil {
				directory.Close()
				return err
			}
			pts.Close()
		}
		if name == "etc" {
			if err := r.content(directory, "hostname", []byte("rosetta\n"), 0o644); err != nil {
				directory.Close()
				return err
			}
			if err := r.content(directory, "motd", []byte("欢迎使用 Rosetta\n"), 0o644); err != nil {
				directory.Close()
				return err
			}
		}
		directory.Close()
	}
	return nil
}

func (r *rootfs) directory(parent *filebackend.File, name string) (*filebackend.File, error) {
	child, err := parent.Lookup(name)
	if err == unix.ENOENT {
		child, err = parent.Mkdir(name, 0o755, 0, 0)
		if err == unix.EEXIST {
			child, err = parent.Lookup(name)
		}
	}
	if err != nil {
		return nil, err
	}
	var stat unix.Statx_t
	if err := child.Stat(child.FD(), &stat); err != nil {
		child.Close()
		return nil, err
	}
	if uint32(stat.Mode)&unix.S_IFMT != unix.S_IFDIR {
		child.Close()
		return nil, unix.ENOTDIR
	}
	return child.(*filebackend.File), nil
}

func (r *rootfs) content(parent *filebackend.File, name string, data []byte, mode linux.FileMode) error {
	existing, err := parent.Lookup(name)
	if err == nil {
		defer existing.Close()
		fd, err := existing.Open(unix.O_RDONLY)
		if err != nil {
			return err
		}
		file := os.NewFile(uintptr(fd), name)
		contents, readErr := io.ReadAll(io.LimitReader(file, int64(len(data))+1))
		closeErr := file.Close()
		if readErr != nil {
			return readErr
		}
		if closeErr != nil {
			return closeErr
		}
		if bytes.Equal(contents, data) {
			var stat unix.Statx_t
			if err := existing.Stat(existing.FD(), &stat); err != nil {
				return err
			}
			if uint32(stat.Mode)&0o7777 != uint32(mode) {
				return existing.Chmod(uint32(mode))
			}
			return nil
		}
	} else if err != unix.ENOENT {
		return err
	}
	return parent.Replace(name, data, mode, 0, 0)
}
