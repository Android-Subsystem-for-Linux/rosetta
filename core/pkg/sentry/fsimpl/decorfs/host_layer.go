//go:build linux || android

package decorfs

import (
	"strings"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/hostcompat"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
)

// A layer mount stores overlay metadata in the OCI layer format, as
// fuse-overlayfs does without privileges: a whiteout of X is the empty regular
// file .wh.X and an opaque directory contains .wh..wh..opq. decorfs presents
// them to gVisor overlay as a 0:0 character device and the opaque xattr.
const (
	whiteoutPrefix = ".wh."
	// Entries with this prefix are layer metadata (the opaque marker and AUFS
	// link directories), never whiteouts of a name.
	layerMetaPrefix = ".wh..wh."
	opaqueMarker    = ".wh..wh..opq"
	opaqueXattr     = linux.XATTR_TRUSTED_PREFIX + "overlay.opaque"
)

// reserved reports names that the layer format cannot represent as entries.
func (f *hostFile) reserved(name string) bool {
	return f.layer && strings.HasPrefix(name, whiteoutPrefix)
}

// hostName is the directory entry that holds the name in its parent.
func (f *hostFile) hostName(name string) string {
	if f.whiteout {
		return whiteoutPrefix + name
	}
	return name
}

func (f *hostFile) presentWhiteout() {
	f.whiteout, f.fileType = true, unix.S_IFCHR
}

// lookupWhiteoutLocked resolves a name missing from a layer directory. Lookup
// of names too long to have a whiteout reports them absent.
func (f *hostFile) lookupWhiteoutLocked(name string, stat *unix.Statx_t) (*hostFile, error) {
	fd, err := unix.Openat(f.FD(), whiteoutPrefix+name, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err == unix.ENAMETOOLONG {
		return nil, unix.ENOENT
	}
	if err != nil {
		return nil, err
	}
	entry, err := f.fs.newFileWithStat(fd, f.readonly, stat)
	if err != nil {
		return nil, err
	}
	entry.layer = true
	entry.presentWhiteout()
	return entry, nil
}

// layerDirents replaces .wh.X with a whiteout entry named X. A real X takes
// precedence, as in lookup.
func layerDirents(entries []hostDirent) []hostDirent {
	names := make(map[string]struct{}, len(entries))
	for _, e := range entries {
		if !strings.HasPrefix(e.Name, whiteoutPrefix) {
			names[e.Name] = struct{}{}
		}
	}
	result := entries[:0]
	for _, e := range entries {
		if strings.HasPrefix(e.Name, layerMetaPrefix) {
			continue
		}
		if name, ok := strings.CutPrefix(e.Name, whiteoutPrefix); ok {
			if _, shadowed := names[name]; shadowed {
				continue
			}
			e.Name, e.Type = name, uint8(unix.S_IFCHR>>12)
		}
		result = append(result, e)
	}
	return result
}

func (f *hostFile) createWhiteout(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID) (*hostFile, error) {
	if !f.validName(name) || f.hidden(name) || f.reserved(name) {
		return nil, unix.EINVAL
	}
	child, _, err := f.birthEntry(whiteoutPrefix+name, linux.ModeRegular|mode.Permissions(), uid, gid, func(staged string) (int, error) {
		fd, err := unix.Openat(f.FD(), staged, unix.O_CREAT|unix.O_EXCL|unix.O_WRONLY|unix.O_NOFOLLOW|unix.O_CLOEXEC, uint32(mode.Permissions()))
		if err != nil {
			return -1, err
		}
		return -1, unix.Close(fd)
	})
	if err != nil {
		return nil, err
	}
	child.presentWhiteout()
	return child, nil
}

// opaqueDirectory reports whether name is the overlay opaque attribute of a
// layer directory, which lives in its marker entry rather than the xattr table.
func (f *hostFile) opaqueDirectory(name string) bool {
	return f.layer && f.fileType == unix.S_IFDIR && name == opaqueXattr
}

func (f *hostFile) opaqueLocked() (bool, error) {
	var stat unix.Statx_t
	err := hostcompat.Statx(f.FD(), opaqueMarker, unix.AT_SYMLINK_NOFOLLOW, 0, &stat)
	if err == unix.ENOENT {
		return false, nil
	}
	return err == nil, err
}

func (f *hostFile) opaque() (bool, error) {
	var opaque bool
	err := f.observeAccess(unix.S_IXUSR, func() error {
		var err error
		opaque, err = f.opaqueLocked()
		return err
	})
	return opaque, err
}

func (f *hostFile) setOpaqueLocked(value string, flags uint32) error {
	if value != "y" {
		return unix.EINVAL
	}
	return f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		exists, err := f.opaqueLocked()
		switch {
		case err != nil:
			return err
		case exists && flags&unix.XATTR_CREATE != 0:
			return unix.EEXIST
		case exists:
			return nil
		case flags&unix.XATTR_REPLACE != 0:
			return unix.ENODATA
		}
		fd, err := unix.Openat(f.FD(), opaqueMarker, unix.O_CREAT|unix.O_EXCL|unix.O_WRONLY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0o700)
		if err != nil {
			return err
		}
		return unix.Close(fd)
	})
}

func (f *hostFile) removeOpaqueLocked() error {
	err := f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Unlinkat(f.FD(), opaqueMarker, 0) })
	if err == unix.ENOENT {
		return unix.ENODATA
	}
	return err
}

// rmdirLayerLocked removes a directory whose remaining entry may be its opaque
// marker. The marker is the directory's own attribute and is restored if the
// directory survives. The caller holds the namespace lease of f and dir.
func (f *hostFile) rmdirLayerLocked(dir *hostFile, name string) error {
	rmdir := func() error {
		return f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Unlinkat(f.FD(), name, unix.AT_REMOVEDIR) })
	}
	err := rmdir()
	if err != unix.ENOTEMPTY && err != unix.EEXIST {
		return err
	}
	if removeErr := dir.removeOpaqueLocked(); removeErr == unix.ENODATA {
		return err
	} else if removeErr != nil {
		return removeErr
	}
	if err = rmdir(); err != nil {
		if restoreErr := dir.setOpaqueLocked("y", 0); restoreErr != nil {
			log.Warningf("decorfs: restoring opaque marker of %q after rmdir failure %v: %v", name, err, restoreErr)
		}
	}
	return err
}
