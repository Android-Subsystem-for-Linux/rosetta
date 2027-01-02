package layer

import (
	"errors"
	"io/fs"
	"os"
	"path"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"
)

// LstatMode returns the FileMode at cleanPath without following symlinks.
func (v *View) LstatMode(cleanPath string) (os.FileMode, error) {
	node, err := v.lookupNoFollow(path.Clean("/" + cleanPath))
	if err != nil {
		return 0, err
	}
	defer node.close()
	return UnixModeToFileMode(uint32(node.stat.Mode)), nil
}

// ReadlinkNoFollow returns the raw symlink target at cleanPath without
// following symlinks on parent components.
func (v *View) ReadlinkNoFollow(cleanPath string) (string, error) {
	node, err := v.lookupNoFollow(path.Clean("/" + cleanPath))
	if err != nil {
		return "", err
	}
	defer node.close()
	if !node.isSymlink() {
		return "", unix.EINVAL
	}
	target, err := node.file.Readlink()
	if err != nil {
		return "", mapHostErr(err)
	}
	return target, nil
}

// StatNoFollow returns full decorfs metadata at cleanPath without following
// symlinks on any component.
func (v *View) StatNoFollow(cleanPath string) (*EntryInfo, error) {
	node, err := v.lookupNoFollow(path.Clean("/" + cleanPath))
	if err != nil {
		return nil, err
	}
	defer node.close()
	return entryFromNode(node)
}

// OpenNoFollow opens the regular file at cleanPath for reading without
// following symlinks on any component.
func (v *View) OpenNoFollow(cleanPath string) (*os.File, error) {
	clean := path.Clean("/" + cleanPath)
	node, err := v.lookupNoFollow(clean)
	if err != nil {
		return nil, err
	}
	defer node.close()
	if node.isDir() {
		return nil, &os.PathError{Op: "open", Path: clean, Err: unix.EISDIR}
	}
	if node.isSymlink() {
		return nil, &os.PathError{Op: "open", Path: clean, Err: unix.ELOOP}
	}
	if !node.isRegular() {
		return nil, &os.PathError{Op: "open", Path: clean, Err: unix.EINVAL}
	}
	fd, err := node.file.Open(unix.O_RDONLY)
	if err != nil {
		return nil, mapHostErr(err)
	}
	return os.NewFile(uintptr(fd), clean), nil
}

// WalkTree visits rootPath and all descendants in lexical order without
// following symlinks. Missing rootPath returns nil (matching filepath.Walk
// callers that ignore a missing scan root); a non-directory ancestor returns
// ENOTDIR. Regular files are emitted directly from decorfs.HostFile.ReadDir
// dirent types (which already resolve emulated l2s hardlinks) with zero
// per-file Lookup or Stat syscalls.
func (v *View) WalkTree(rootPath string, fn func(rel string, mode os.FileMode, linkname string) error) error {
	cleanRoot := path.Clean("/" + rootPath)
	rootNode, err := v.lookupNoFollow(cleanRoot)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	defer rootNode.close()

	mode := UnixModeToFileMode(uint32(rootNode.stat.Mode))
	if rootNode.isSymlink() {
		target, err := rootNode.file.Readlink()
		if err != nil {
			return mapHostErr(err)
		}
		return fn(cleanRoot, mode, target)
	}
	if err := fn(cleanRoot, mode, ""); err != nil {
		return err
	}
	if !rootNode.isDir() || (len(v.layers) == 0 && len(v.mounts) == 0) {
		return nil
	}
	return v.walkDirNode(rootNode, fn)
}

func (v *View) walkDirNode(dirNode *resolvedNode, fn func(rel string, mode os.FileMode, linkname string) error) error {
	children, err := v.mergedDirChildren(dirNode)
	if err != nil {
		return err
	}
	for _, mc := range children {
		childPath := path.Join(dirNode.path, mc.name)
		if !v.hasNestedMount(dirNode, childPath) && mc.firstDir != nil {
			if mc.dType == unix.DT_LNK {
				target, err := readSymlinkChild(mc.firstDir, mc.name)
				if errors.Is(err, os.ErrNotExist) {
					continue
				}
				if err != nil {
					return err
				}
				if err := fn(childPath, os.ModeSymlink|0o777, target); err != nil {
					return err
				}
				continue
			}
			if mc.dType != unix.DT_DIR && mc.dType != unix.DT_UNKNOWN {
				if err := fn(childPath, fileModeFromDType(mc.dType), ""); err != nil {
					return err
				}
				continue
			}
		}

		child, err := v.lookupMergedChild(dirNode, mc)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return err
		}
		if err := v.emitAndDescend(child, fn); err != nil {
			return err
		}
	}
	return nil
}

func (v *View) emitAndDescend(child *resolvedNode, fn func(rel string, mode os.FileMode, linkname string) error) error {
	defer child.close()
	mode := UnixModeToFileMode(uint32(child.stat.Mode))
	var linkname string
	if child.isSymlink() {
		var err error
		linkname, err = child.file.Readlink()
		if err != nil {
			return mapHostErr(err)
		}
	}
	if err := fn(child.path, mode, linkname); err != nil {
		return err
	}
	if child.isDir() {
		return v.walkDirNode(child, fn)
	}
	return nil
}

// WalkEntries visits rootPath and all descendants in lexical order without
// following symlinks, passing full decorfs EntryInfo for every entry. Missing
// rootPath returns nil. Returning fs.SkipDir skips descending into the current
// directory; returning fs.SkipAll stops the walk and returns nil.
func (v *View) WalkEntries(rootPath string, fn func(info *EntryInfo) error) error {
	cleanRoot := path.Clean("/" + rootPath)
	rootNode, err := v.lookupNoFollow(cleanRoot)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	err = v.emitEntryAndDescend(rootNode, fn)
	if errors.Is(err, fs.SkipAll) || errors.Is(err, fs.SkipDir) {
		return nil
	}
	return err
}

func (v *View) emitEntryAndDescend(node *resolvedNode, fn func(info *EntryInfo) error) error {
	defer node.close()
	info, err := entryFromNode(node)
	if err != nil {
		return err
	}
	if err := fn(info); err != nil {
		if errors.Is(err, fs.SkipDir) && node.isDir() {
			return nil
		}
		return err
	}
	if !node.isDir() || (len(v.layers) == 0 && len(v.mounts) == 0) {
		return nil
	}
	return v.walkDirEntries(node, fn)
}

func (v *View) walkDirEntries(dirNode *resolvedNode, fn func(info *EntryInfo) error) error {
	children, err := v.mergedDirChildren(dirNode)
	if err != nil {
		return err
	}
	for _, mc := range children {
		child, err := v.lookupMergedChild(dirNode, mc)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return err
		}
		if err := v.emitEntryAndDescend(child, fn); err != nil {
			if errors.Is(err, fs.SkipDir) {
				// Per io/fs.WalkDir, returning fs.SkipDir on a non-directory
				// skips the remaining entries of the enclosing directory.
				return nil
			}
			return err
		}
	}
	return nil
}

func (v *View) hasNestedMount(parent *resolvedNode, childPath string) bool {
	if len(v.mounts) == 0 {
		return false
	}
	m, _ := v.matchMount(childPath)
	return m != nil && m != parent.mount
}

func readSymlinkChild(dir *decorfs.HostFile, name string) (string, error) {
	child, err := dir.Lookup(name)
	if err != nil {
		return "", mapHostErr(err)
	}
	defer child.Close()
	target, err := child.Readlink()
	if err != nil {
		return "", mapHostErr(err)
	}
	return target, nil
}

func fileModeFromDType(dType uint8) os.FileMode {
	switch dType {
	case unix.DT_DIR:
		return os.ModeDir
	case unix.DT_LNK:
		return os.ModeSymlink
	case unix.DT_FIFO:
		return os.ModeNamedPipe
	case unix.DT_SOCK:
		return os.ModeSocket
	case unix.DT_CHR:
		return os.ModeDevice | os.ModeCharDevice
	case unix.DT_BLK:
		return os.ModeDevice
	default:
		return 0
	}
}
