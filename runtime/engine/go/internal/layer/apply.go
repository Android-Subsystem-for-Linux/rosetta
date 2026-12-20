// Package layer writes OCI image layers into the layer directories that a
// Sentry stacks with gVisor overlay, without host mounts. Files go through
// decorfs, which keeps the owners, xattrs and hardlinks that the app cannot
// store on Android.
package layer

import (
	"archive/tar"
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"slices"
	"strings"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/containerd/log"
	"golang.org/x/sys/unix"
)

const (
	whiteoutPrefix = ".wh."
	opaqueMarker   = whiteoutPrefix + whiteoutPrefix + ".opq"
	// OpaqueXattr marks a directory that hides the directories below it, as
	// gVisor overlay and Linux overlayfs read it.
	OpaqueXattr = "trusted.overlay.opaque"
	xattrRecord = "SCHILY.xattr."
)

// Apply extracts the uncompressed layer tar r into dir, the directory of one
// layer. Whiteouts stay as the .wh. files of the OCI layer format, which the
// Sentry's overlay reads; an opaque marker becomes the OpaqueXattr of its
// directory. Device nodes are skipped, as in rootless containers.
func Apply(host *decorfs.Host, dir string, r io.Reader) error {
	root, err := host.Resolve(dir, false)
	if err != nil {
		return err
	}
	a := &applier{dirs: map[string]*decorfs.HostFile{"": root}}
	defer a.close()
	tr := tar.NewReader(r)
	for {
		hdr, err := tr.Next()
		if err == io.EOF {
			break
		}
		if err != nil {
			return err
		}
		if err := a.entry(hdr, tr); err != nil {
			return fmt.Errorf("layer entry %q: %w", hdr.Name, err)
		}
	}
	return finishDeferredDirs(a.deferred, func(p string) (*decorfs.HostFile, bool, error) {
		dir, err := a.dir(p)
		return dir, false, err
	})
}

type applier struct {
	// dirs holds the directories created or opened so far by layer path.
	dirs map[string]*decorfs.HostFile
	// deferred holds the directory metadata applied deepest-first after contents.
	deferred []deferredDir
}

func (a *applier) close() {
	for _, dir := range a.dirs {
		dir.Close()
	}
}

// clean turns a tar path into a path relative to the layer root. Absolute
// paths and ".." stay inside the root.
func clean(name string) string {
	return strings.TrimPrefix(path.Clean("/"+name), "/")
}

func (a *applier) entry(hdr *tar.Header, r io.Reader) error {
	name := clean(hdr.Name)
	if name == "" {
		return nil
	}
	parent, err := a.dir(path.Dir(name))
	if err != nil {
		return err
	}
	base := path.Base(name)
	if base == opaqueMarker {
		return parent.SetXattr(OpaqueXattr, "y", 0)
	}
	if hdr.Typeflag == tar.TypeChar || hdr.Typeflag == tar.TypeBlock {
		log.L.WithField("path", name).Debug("skipping a device node in an image layer")
		return nil
	}
	if hdr.Typeflag == tar.TypeXGlobalHeader {
		return nil
	}
	if done, err := a.replace(parent, name, hdr); done || err != nil {
		return err
	}
	uid, gid := uint32(hdr.Uid), uint32(hdr.Gid)
	switch hdr.Typeflag {
	case tar.TypeDir:
		// Mode and times are applied after the directory's contents.
		file, err := parent.Mkdir(base, 0o700, uid, gid)
		if err != nil {
			return err
		}
		a.dirs[name] = file
		a.deferred = append(a.deferred, deferredDirFromHeader(name, hdr))
		return setXattrs(file, hdr)
	case tar.TypeLink:
		target, err := a.lookup(clean(hdr.Linkname))
		if err != nil {
			return err
		}
		file, err := parent.Link(target, base)
		target.Close()
		if err != nil {
			return err
		}
		// A hardlink shares the inode, whose attributes came with its first name.
		file.Close()
		return nil
	default:
		return createNonDirEntry(parent, base, name, hdr, uid, gid, r, nil)
	}
}

func createNonDirEntry(
	parent *decorfs.HostFile,
	base, displayName string,
	hdr *tar.Header,
	uid uint32,
	gid uint32,
	r io.Reader,
	mapErr func(error) error,
) error {
	wrap := func(err error) error {
		if err != nil && mapErr != nil {
			return mapErr(err)
		}
		return err
	}
	var (
		file *decorfs.HostFile
		err  error
	)
	switch hdr.Typeflag {
	case tar.TypeReg:
		var fd int
		file, fd, err = parent.Create(base, unix.O_WRONLY, 0o600, uid, gid)
		if err != nil {
			return wrap(err)
		}
		data := os.NewFile(uintptr(fd), displayName)
		_, copyErr := io.Copy(data, r)
		err = errors.Join(copyErr, data.Close())
	case tar.TypeSymlink:
		file, err = parent.Symlink(base, hdr.Linkname, uid, gid)
	case tar.TypeFifo:
		perm := uint32(hdr.Mode & 0o7777)
		file, err = parent.Mknod(base, unix.S_IFIFO|perm, uid, gid, 0, 0)
	default:
		return fmt.Errorf("unsupported tar type %q", hdr.Typeflag)
	}
	if file != nil {
		defer file.Close()
	}
	if err != nil {
		return wrap(err)
	}
	if err := setXattrs(file, hdr); err != nil {
		return err
	}
	return setModeAndTimes(file, hdr)
}

// replace removes an entry that this layer already wrote at name, as a later
// tar entry replaces an earlier one. An existing directory stays when the new
// entry is also a directory; it reports done after updating its attributes.
func (a *applier) replace(parent *decorfs.HostFile, name string, hdr *tar.Header) (bool, error) {
	existing, err := parent.Lookup(path.Base(name))
	if errors.Is(err, unix.ENOENT) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	defer existing.Close()
	var stat unix.Statx_t
	if err := existing.Stat(existing.FD(), &stat); err != nil {
		return false, err
	}
	if hdr.Typeflag == tar.TypeDir && stat.Mode&unix.S_IFMT == unix.S_IFDIR {
		if _, err := existing.SetStat(&decorfs.SetStatOptions{Mask: decorfs.SetStatUID | decorfs.SetStatGID, UID: uint32(hdr.Uid), GID: uint32(hdr.Gid)}, false); err != nil {
			return false, err
		}
		a.deferred = append(a.deferred, deferredDirFromHeader(name, hdr))
		return true, setXattrs(existing, hdr)
	}
	prefix := name + "/"
	for k, dir := range a.dirs {
		if k == name || strings.HasPrefix(k, prefix) {
			dir.Close()
			delete(a.dirs, k)
		}
	}
	if stat.Mode&unix.S_IFMT == unix.S_IFDIR {
		a.deferred = pruneDeferredDirs(a.deferred, name)
	}
	return false, parent.RemoveAll(path.Base(name))
}

// dir returns the directory at a layer path, creating missing directories as
// root with mode 0755, as containerd does for a tar without parent entries.
func (a *applier) dir(name string) (*decorfs.HostFile, error) {
	if name == "." {
		name = ""
	}
	if dir, ok := a.dirs[name]; ok {
		return dir, nil
	}
	parent, err := a.dir(path.Dir(name))
	if err != nil {
		return nil, err
	}
	base := path.Base(name)
	dir, err := parent.Lookup(base)
	if errors.Is(err, unix.ENOENT) {
		dir, err = parent.Mkdir(base, 0o755, 0, 0)
	}
	if err != nil {
		return nil, err
	}
	a.dirs[name] = dir
	return dir, nil
}

// lookup opens the entry at a layer path without following symlinks.
func (a *applier) lookup(name string) (*decorfs.HostFile, error) {
	parent, err := a.dir(path.Dir(name))
	if err != nil {
		return nil, err
	}
	return parent.Lookup(path.Base(name))
}

// deferredDir records directory mode and timestamps to apply deepest-first
// after contents have been created.
type deferredDir struct {
	path  string
	perm  uint16
	atime time.Time
	mtime time.Time
}

func deferredDirFromHeader(p string, hdr *tar.Header) deferredDir {
	atime := hdr.AccessTime
	if atime.IsZero() {
		atime = hdr.ModTime
	}
	return deferredDir{
		path:  p,
		perm:  uint16(hdr.Mode & 0o7777),
		atime: atime,
		mtime: hdr.ModTime,
	}
}

func (d deferredDir) apply(dir *decorfs.HostFile) error {
	_, err := dir.SetStat(&decorfs.SetStatOptions{
		Mask:  decorfs.SetStatMode | decorfs.SetStatAtime | decorfs.SetStatMtime,
		Mode:  uint32(d.perm & 0o7777),
		Atime: timestamp(d.atime),
		Mtime: timestamp(d.mtime),
	}, false)
	return err
}

func pruneDeferredDirs(dirs []deferredDir, target string) []deferredDir {
	prefix := target + "/"
	return slices.DeleteFunc(dirs, func(d deferredDir) bool {
		return d.path == target || strings.HasPrefix(d.path, prefix)
	})
}

// finishDeferredDirs applies mode and times deepest-first so creating contents
// neither needs final permissions nor clobbers final timestamps.
func finishDeferredDirs(dirs []deferredDir, open func(string) (*decorfs.HostFile, bool, error)) error {
	for _, d := range slices.Backward(dirs) {
		dir, shouldClose, err := open(d.path)
		if err != nil {
			return fmt.Errorf("finalizing directory %q: %w", d.path, err)
		}
		err = d.apply(dir)
		if shouldClose {
			dir.Close()
		}
		if err != nil {
			return fmt.Errorf("finalizing directory %q: %w", d.path, err)
		}
	}
	return nil
}

func setXattrs(file *decorfs.HostFile, hdr *tar.Header) error {
	for key, value := range hdr.PAXRecords {
		name, ok := strings.CutPrefix(key, xattrRecord)
		if !ok {
			continue
		}
		// decorfs keeps the user, trusted and security.capability names that
		// guests use; others, such as security.selinux, have no meaning in a
		// Sentry. containerd skips unsupported xattrs the same way.
		if err := file.SetXattr(name, value, 0); errors.Is(err, unix.EOPNOTSUPP) {
			log.L.WithField("xattr", name).WithField("path", hdr.Name).Debug("skipping an unsupported xattr in an image layer")
		} else if err != nil {
			return err
		}
	}
	return nil
}

func setModeAndTimes(file *decorfs.HostFile, hdr *tar.Header) error {
	opts := decorfs.SetStatOptions{Mask: decorfs.SetStatAtime | decorfs.SetStatMtime}
	if hdr.Typeflag != tar.TypeSymlink {
		opts.Mask |= decorfs.SetStatMode
		opts.Mode = uint32(hdr.Mode & 0o7777)
	}
	atime := hdr.AccessTime
	if atime.IsZero() {
		atime = hdr.ModTime
	}
	opts.Atime = timestamp(atime)
	opts.Mtime = timestamp(hdr.ModTime)
	_, err := file.SetStat(&opts, false)
	return err
}

func timestamp(t time.Time) unix.Timespec {
	return unix.Timespec{Sec: t.Unix(), Nsec: int64(t.Nanosecond())}
}
