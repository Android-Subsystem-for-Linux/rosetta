package layer

import (
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"
)

// CopyDir copies the merged directory at srcPath into destDir if destDir is
// currently empty, preserving decorfs virtual owners, modes, timestamps,
// xattrs, symlinks, FIFOs, and hardlinks directly without tar serialization.
func (v *View) CopyDir(srcPath, destDir string) error {
	existing, err := os.ReadDir(destDir)
	if err != nil {
		return err
	}
	if len(existing) != 0 {
		return nil
	}
	srcNode, err := v.resolve(srcPath, true)
	if err != nil {
		return err
	}
	defer srcNode.close()
	if !srcNode.isDir() {
		return unix.ENOTDIR
	}
	destRoot, err := v.host.Resolve(destDir, false)
	if err != nil {
		return mapHostErr(err)
	}
	defer destRoot.Close()

	dc := &dirCopier{
		v:           v,
		destRoot:    destRoot,
		links:       make(map[inodeID]string),
		linkParents: make(map[string]deferredDir),
		copyBuf:     make([]byte, 32<<10),
	}
	if err := dc.copyDirContents(srcNode, destRoot, ""); err != nil {
		return err
	}
	return dc.restoreDirtyLinkParents()
}

type dirCopier struct {
	v            *View
	destRoot     *decorfs.HostFile
	links        map[inodeID]string
	linkParents  map[string]deferredDir
	dirtyParents map[string]struct{}
	copyBuf      []byte
}

func (dc *dirCopier) copyDirContents(srcDir *resolvedNode, dstDir *decorfs.HostFile, relDir string) error {
	children, err := dc.v.mergedDirChildren(srcDir)
	if err != nil {
		return err
	}
	for _, mc := range children {
		child, err := dc.v.lookupMergedChild(srcDir, mc)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return fmt.Errorf("copying %q: %w", path.Join(relDir, mc.name), err)
		}
		rel := mc.name
		if relDir != "" {
			rel = relDir + "/" + mc.name
		}
		err = dc.copyEntry(child, dstDir, mc.name, relDir, rel)
		child.close()
		if err != nil {
			return fmt.Errorf("copying %q: %w", rel, err)
		}
	}
	return nil
}

func (dc *dirCopier) copyEntry(child *resolvedNode, dstDir *decorfs.HostFile, name, relDir, rel string) error {
	stat := &child.stat
	fileType := uint32(stat.Mode) & unix.S_IFMT
	uid, gid := stat.Uid, stat.Gid
	perm := stat.Mode & 0o7777

	switch fileType {
	case unix.S_IFDIR:
		sub, err := dstDir.Mkdir(name, 0o700, uid, gid)
		if err != nil {
			return mapHostErr(err)
		}
		defer sub.Close()
		if err := copyDirectXattrs(child.file, sub); err != nil {
			return err
		}
		if err := dc.copyDirContents(child, sub, rel); err != nil {
			return err
		}
		dm := deferredDir{
			path:  rel,
			perm:  perm,
			atime: statTime(stat.Atime),
			mtime: statTime(stat.Mtime),
		}
		if _, tracked := dc.linkParents[rel]; tracked {
			dc.linkParents[rel] = dm
		}
		return dm.apply(sub)

	case unix.S_IFREG:
		if linked, err := dc.tryHardlink(stat, dstDir, name, relDir, rel); linked || err != nil {
			return err
		}
		dstFile, dstFD, err := dstDir.Create(name, unix.O_WRONLY, 0o600, uid, gid)
		if err != nil {
			return mapHostErr(err)
		}
		defer dstFile.Close()
		if stat.Size > 0 {
			srcFD, serr := child.file.Open(unix.O_RDONLY)
			if serr != nil {
				_ = unix.Close(dstFD)
				return mapHostErr(serr)
			}
			in := os.NewFile(uintptr(srcFD), child.path)
			out := os.NewFile(uintptr(dstFD), rel)
			_, copyErr := io.CopyBuffer(out, in, dc.copyBuf)
			if err := errors.Join(copyErr, in.Close(), out.Close()); err != nil {
				return err
			}
		} else {
			_ = unix.Close(dstFD)
		}
		if err := copyDirectXattrs(child.file, dstFile); err != nil {
			return err
		}
		return applyStatModeAndTimes(dstFile, perm, false, stat)

	case unix.S_IFLNK:
		target, err := child.file.Readlink()
		if err != nil {
			return mapHostErr(err)
		}
		dstLink, err := dstDir.Symlink(name, target, uid, gid)
		if err != nil {
			return mapHostErr(err)
		}
		defer dstLink.Close()
		if err := copyDirectXattrs(child.file, dstLink); err != nil {
			return err
		}
		return applyStatModeAndTimes(dstLink, 0, true, stat)

	case unix.S_IFIFO:
		if linked, err := dc.tryHardlink(stat, dstDir, name, relDir, rel); linked || err != nil {
			return err
		}
		dstFifo, err := dstDir.Mknod(name, unix.S_IFIFO|uint32(perm), uid, gid, 0, 0)
		if err != nil {
			return mapHostErr(err)
		}
		defer dstFifo.Close()
		if err := copyDirectXattrs(child.file, dstFifo); err != nil {
			return err
		}
		return applyStatModeAndTimes(dstFifo, perm, false, stat)

	case unix.S_IFCHR, unix.S_IFBLK, unix.S_IFSOCK:
		return nil

	default:
		return fmt.Errorf("unsupported file mode %#o", stat.Mode)
	}
}

func (dc *dirCopier) tryHardlink(stat *unix.Statx_t, dstDir *decorfs.HostFile, name, relDir, rel string) (bool, error) {
	if stat.Nlink <= 1 {
		return false, nil
	}
	id := inodeID{dev: unix.Mkdev(stat.Dev_major, stat.Dev_minor), ino: stat.Ino}
	first, seen := dc.links[id]
	if !seen {
		dc.links[id] = rel
		if relDir != "" {
			if _, ok := dc.linkParents[relDir]; !ok {
				dc.linkParents[relDir] = deferredDir{}
			}
		}
		return false, nil
	}
	target, err := lookupRelative(dc.destRoot, first)
	if err != nil {
		return false, err
	}
	linked, err := dstDir.Link(target, name)
	target.Close()
	if err != nil {
		return false, mapHostErr(err)
	}
	linked.Close()
	// First-time Android l2s conversion renames the original entry inside its
	// parent directory; mark that directory so its final mode/mtime are restored.
	if parentDir := path.Dir(first); parentDir != "." && parentDir != "" {
		if dc.dirtyParents == nil {
			dc.dirtyParents = make(map[string]struct{})
		}
		dc.dirtyParents[parentDir] = struct{}{}
	}
	return true, nil
}

func (dc *dirCopier) restoreDirtyLinkParents() error {
	for rel := range dc.dirtyParents {
		dm, ok := dc.linkParents[rel]
		if !ok || dm.path == "" {
			continue
		}
		dir, err := lookupRelative(dc.destRoot, rel)
		if err != nil {
			return fmt.Errorf("finalizing directory %q: %w", rel, err)
		}
		err = dm.apply(dir)
		dir.Close()
		if err != nil {
			return fmt.Errorf("finalizing directory %q: %w", rel, err)
		}
	}
	return nil
}

func lookupRelative(root *decorfs.HostFile, rel string) (*decorfs.HostFile, error) {
	segs := splitSegments(rel)
	if len(segs) == 0 {
		return nil, unix.ENOENT
	}
	cur := root
	owned := false
	for _, seg := range segs {
		next, err := cur.Lookup(seg)
		if owned {
			cur.Close()
		}
		if err != nil {
			return nil, mapHostErr(err)
		}
		cur = next
		owned = true
	}
	return cur, nil
}

func applyStatModeAndTimes(f *decorfs.HostFile, perm uint16, isSymlink bool, stat *unix.Statx_t) error {
	opts := decorfs.SetStatOptions{
		Mask:  decorfs.SetStatAtime | decorfs.SetStatMtime,
		Atime: unix.Timespec{Sec: stat.Atime.Sec, Nsec: int64(stat.Atime.Nsec)},
		Mtime: unix.Timespec{Sec: stat.Mtime.Sec, Nsec: int64(stat.Mtime.Nsec)},
	}
	if !isSymlink {
		opts.Mask |= decorfs.SetStatMode
		opts.Mode = uint32(perm & 0o7777)
	}
	_, err := f.SetStat(&opts, false)
	return err
}

func isOverlayXattr(name string) bool {
	return strings.HasPrefix(name, "trusted.overlay.") || strings.HasPrefix(name, "user.overlay.")
}

func copyDirectXattrs(src, dst *decorfs.HostFile) error {
	attrs, err := src.AllXattrs()
	if err != nil || len(attrs) == 0 {
		return err
	}
	for name, val := range attrs {
		if isOverlayXattr(name) {
			continue
		}
		if err := dst.SetXattr(name, val, 0); err != nil && !errors.Is(err, unix.EOPNOTSUPP) {
			return err
		}
	}
	return nil
}
