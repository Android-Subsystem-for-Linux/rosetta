package layer

import (
	"errors"
	"fmt"
	"os"
	"path"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"
)

// Owner specifies virtual UID/GID metadata stored through decorfs.
type Owner struct {
	UID uint32
	GID uint32
}

// EntryInfo holds merged stat, symlink target, and guest xattrs for one entry.
type EntryInfo struct {
	Name     string
	Path     string
	Stat     unix.Statx_t
	Linkname string
	Xattrs   map[string][]byte
}

// IsDir reports whether the entry is a directory.
func (e *EntryInfo) IsDir() bool {
	return uint32(e.Stat.Mode)&unix.S_IFMT == unix.S_IFDIR
}

// IsSymlink reports whether the entry is a symbolic link.
func (e *EntryInfo) IsSymlink() bool {
	return uint32(e.Stat.Mode)&unix.S_IFMT == unix.S_IFLNK
}

// IsRegular reports whether the entry is a regular file.
func (e *EntryInfo) IsRegular() bool {
	return uint32(e.Stat.Mode)&unix.S_IFMT == unix.S_IFREG
}

// OpenFile resolves containerPath (following symlinks inside root) and returns
// a read-only *os.File for its contents.
func (v *View) OpenFile(containerPath string) (*os.File, error) {
	node, err := v.resolve(containerPath, true)
	if err != nil {
		return nil, err
	}
	defer node.close()
	if node.isDir() {
		return nil, &os.PathError{Op: "open", Path: containerPath, Err: unix.EISDIR}
	}
	fd, err := node.file.Open(unix.O_RDONLY)
	if err != nil {
		return nil, mapHostErr(err)
	}
	return os.NewFile(uintptr(fd), containerPath), nil
}

// StatRaw resolves containerPath and returns its full decorfs metadata.
func (v *View) StatRaw(containerPath string, followLast bool) (*EntryInfo, error) {
	node, err := v.resolve(containerPath, followLast)
	if err != nil {
		return nil, err
	}
	defer node.close()
	return entryFromNode(node)
}

// ReadDirEntries returns sorted direct children of the directory at containerPath.
func (v *View) ReadDirEntries(containerPath string) ([]*EntryInfo, error) {
	node, err := v.resolve(containerPath, true)
	if err != nil {
		return nil, err
	}
	defer node.close()
	if !node.isDir() {
		return nil, &os.PathError{Op: "readdir", Path: containerPath, Err: unix.ENOTDIR}
	}
	children, err := v.mergedDirChildren(node)
	if err != nil {
		return nil, err
	}
	entries := make([]*EntryInfo, 0, len(children))
	for _, mc := range children {
		child, err := v.lookupMergedChild(node, mc)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return nil, err
		}
		info, err := entryFromNode(child)
		child.close()
		if err != nil {
			return nil, err
		}
		entries = append(entries, info)
	}
	return entries, nil
}

func entryFromNode(node *resolvedNode) (*EntryInfo, error) {
	info := &EntryInfo{
		Name: path.Base(node.path),
		Path: node.path,
		Stat: node.stat,
	}
	if node.isSymlink() {
		target, err := node.file.Readlink()
		if err != nil {
			return nil, mapHostErr(err)
		}
		info.Linkname = target
	}
	if node.file != nil {
		attrs, err := node.file.AllXattrs()
		if err != nil {
			return nil, err
		}
		for name, val := range attrs {
			if isOverlayXattr(name) {
				continue
			}
			if info.Xattrs == nil {
				info.Xattrs = make(map[string][]byte, len(attrs))
			}
			info.Xattrs[name] = []byte(val)
		}
	}
	return info, nil
}

// ResolveWildcards expands shell-style glob patterns inside the merged View,
// matching fsutil/copy.ResolveWildcards behavior.
func (v *View) ResolveWildcards(pattern string, followSymlinks bool) ([]string, error) {
	trailingSlash := strings.HasSuffix(pattern, "/") || strings.HasSuffix(pattern, "/.")
	cleanPat := path.Clean("/" + pattern)
	if !hasWildcard(cleanPat) {
		node, err := v.resolve(pattern, followSymlinks || trailingSlash)
		if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOTDIR) {
			return nil, nil
		}
		if err != nil {
			return nil, err
		}
		node.close()
		return []string{pattern}, nil
	}

	segs := splitSegments(cleanPat)
	cur := []string{"/"}
	for i, seg := range segs {
		var err error
		cur, err = v.expandWildcardSegment(cur, seg, i == len(segs)-1, followSymlinks, trailingSlash)
		if err != nil || len(cur) == 0 {
			return nil, err
		}
	}
	slices.Sort(cur)
	if trailingSlash {
		for i, p := range cur {
			if p != "/" {
				cur[i] = p + "/"
			}
		}
	}
	return cur, nil
}

func (v *View) expandWildcardSegment(dirs []string, seg string, isLast, followSymlinks, trailingSlash bool) ([]string, error) {
	var next []string
	for _, dirPath := range dirs {
		if !hasWildcard(seg) {
			cand := path.Join(dirPath, seg)
			node, err := v.resolve(cand, !isLast || followSymlinks || trailingSlash)
			if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOTDIR) {
				continue
			}
			if err != nil {
				return nil, err
			}
			if isLast || node.isDir() {
				next = append(next, cand)
			}
			node.close()
			continue
		}
		dirNode, err := v.resolve(dirPath, true)
		if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOTDIR) {
			continue
		}
		if err != nil {
			return nil, err
		}
		if !dirNode.isDir() {
			dirNode.close()
			continue
		}
		children, err := v.mergedDirChildren(dirNode)
		if err != nil {
			dirNode.close()
			return nil, err
		}
		for _, mc := range children {
			matched, err := filepath.Match(seg, mc.name)
			if err != nil {
				dirNode.close()
				return nil, err
			}
			if !matched {
				continue
			}
			cand := path.Join(dirPath, mc.name)
			if !isLast || trailingSlash {
				child, err := v.lookupMergedChild(dirNode, mc)
				if err != nil {
					continue
				}
				isDir := child.isDir()
				isLink := child.isSymlink()
				child.close()
				if isLink {
					resolved, rerr := v.resolve(cand, true)
					if rerr != nil {
						continue
					}
					isDir = resolved.isDir()
					resolved.close()
				}
				if !isDir {
					continue
				}
			}
			next = append(next, cand)
		}
		dirNode.close()
	}
	return next, nil
}

func hasWildcard(s string) bool {
	for i := 0; i < len(s); i++ {
		switch s[i] {
		case '\\':
			i++
		case '*', '?', '[':
			return true
		}
	}
	return false
}

// Mkdir creates a directory at containerPath in the writable upper layer.
func (v *View) Mkdir(containerPath string, mode os.FileMode, makeParents bool, owner *Owner, mtime *time.Time) error {
	cleanPath := path.Clean("/" + containerPath)
	if cleanPath == "/" {
		return nil
	}
	if !makeParents {
		parentNode, err := v.resolve(path.Dir(cleanPath), true)
		if err != nil {
			return err
		}
		isDir := parentNode.isDir()
		parentNode.close()
		if !isDir {
			return &os.PathError{Op: "mkdir", Path: cleanPath, Err: unix.ENOTDIR}
		}
	}
	parentDir, parentMount, resolvedParent, err := v.ensureWritableDir(path.Dir(cleanPath), false, owner, mtime)
	if err != nil {
		return err
	}
	defer parentDir.Close()

	base := path.Base(cleanPath)
	fullPath := path.Join(resolvedParent, base)
	if node, err := v.lookupNoFollow(fullPath); err == nil {
		isDir := node.isDir()
		node.close()
		if isDir {
			return nil
		}
		return &os.PathError{Op: "mkdir", Path: cleanPath, Err: os.ErrExist}
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}

	uid, gid := ownerIDs(owner)
	perm := fileModeToUnixPerm(mode)
	created, err := mkdirInUpper(parentDir, parentMount, base, uint32(perm), uid, gid, false)
	if err != nil {
		return err
	}
	defer created.Close()
	return applyModeAndMtime(created, perm, false, mtime)
}

// Mkfile creates or replaces a regular file at containerPath with data.
func (v *View) Mkfile(containerPath string, data []byte, mode os.FileMode, owner *Owner, mtime *time.Time) error {
	cleanPath := path.Clean("/" + containerPath)
	if cleanPath == "/" {
		return &os.PathError{Op: "mkfile", Path: cleanPath, Err: unix.EISDIR}
	}
	parentNode, err := v.resolve(path.Dir(cleanPath), true)
	if err != nil {
		return err
	}
	parentClean := parentNode.path
	if !parentNode.isDir() {
		parentNode.close()
		return &os.PathError{Op: "mkfile", Path: cleanPath, Err: unix.ENOTDIR}
	}

	base := path.Base(cleanPath)
	existing, existErr := v.lookupChild(parentNode, base)
	parentNode.close()
	if existErr == nil {
		isDir := existing.isDir()
		existing.close()
		if isDir {
			return &os.PathError{Op: "mkfile", Path: cleanPath, Err: unix.EISDIR}
		}
	} else if !errors.Is(existErr, os.ErrNotExist) {
		return existErr
	}

	parentDir, parentMount, err := v.openOrCopyUpDir(parentClean, false)
	if err != nil {
		return err
	}
	defer parentDir.Close()

	if err := parentDir.Unlink(base, 0); err != nil && !errors.Is(err, unix.ENOENT) {
		return mapHostErr(err)
	}
	if _, err := removeWhiteout(parentDir, parentMount, base); err != nil {
		return err
	}
	uid, gid := ownerIDs(owner)
	file, fd, err := parentDir.Create(base, unix.O_WRONLY, 0o600, uid, gid)
	if err != nil {
		return mapHostErr(err)
	}
	defer file.Close()
	out := os.NewFile(uintptr(fd), cleanPath)
	_, writeErr := out.Write(data)
	closeErr := out.Close()
	if err := errors.Join(writeErr, closeErr); err != nil {
		return err
	}
	return applyModeAndMtime(file, fileModeToUnixPerm(mode), false, mtime)
}

// Symlink creates a symbolic link at newpath pointing to oldpath.
func (v *View) Symlink(oldpath, newpath string, owner *Owner, mtime *time.Time) error {
	cleanPath := path.Clean("/" + newpath)
	if cleanPath == "/" {
		return &os.PathError{Op: "symlink", Path: cleanPath, Err: os.ErrExist}
	}
	parentNode, err := v.resolve(path.Dir(cleanPath), true)
	if err != nil {
		return err
	}
	parentClean := parentNode.path
	if !parentNode.isDir() {
		parentNode.close()
		return &os.PathError{Op: "symlink", Path: cleanPath, Err: unix.ENOTDIR}
	}
	base := path.Base(cleanPath)
	existing, existErr := v.lookupChild(parentNode, base)
	parentNode.close()
	if existErr == nil {
		existing.close()
		return &os.PathError{Op: "symlink", Path: cleanPath, Err: os.ErrExist}
	} else if !errors.Is(existErr, os.ErrNotExist) {
		return existErr
	}

	parentDir, parentMount, err := v.openOrCopyUpDir(parentClean, false)
	if err != nil {
		return err
	}
	defer parentDir.Close()

	if _, err := removeWhiteout(parentDir, parentMount, base); err != nil {
		return err
	}
	uid, gid := ownerIDs(owner)
	link, err := parentDir.Symlink(base, oldpath, uid, gid)
	if err != nil {
		return mapHostErr(err)
	}
	defer link.Close()
	return applyModeAndMtime(link, 0, true, mtime)
}

// Rm removes containerPath (or wildcard matches) from the merged view, writing
// an OCI whiteout marker in upper when the deleted entry exists in a lower layer.
func (v *View) Rm(containerPath string, allowNotFound, allowWildcard bool) error {
	targets := []string{containerPath}
	if allowWildcard {
		matches, err := v.ResolveWildcards(containerPath, false)
		if err != nil {
			return err
		}
		targets = matches
	}
	for _, target := range targets {
		if err := v.rmOne(target, allowNotFound); err != nil {
			return err
		}
	}
	return nil
}

func (v *View) rmOne(rawPath string, allowNotFound bool) error {
	cleanPath := path.Clean("/" + rawPath)
	if cleanPath == "/" {
		return fmt.Errorf("rm: refusing to remove root directory")
	}
	parentNode, err := v.resolve(path.Dir(cleanPath), true)
	if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOTDIR) {
		if allowNotFound {
			return nil
		}
		return &os.PathError{Op: "remove", Path: cleanPath, Err: os.ErrNotExist}
	}
	if err != nil {
		return err
	}
	parentClean := parentNode.path
	if !parentNode.isDir() {
		parentNode.close()
		if allowNotFound {
			return nil
		}
		return &os.PathError{Op: "remove", Path: cleanPath, Err: unix.ENOTDIR}
	}

	base := path.Base(cleanPath)
	fullPath := path.Join(parentClean, base)
	existing, existErr := v.lookupChild(parentNode, base)
	parentNode.close()
	if errors.Is(existErr, os.ErrNotExist) {
		if allowNotFound {
			return nil
		}
		return &os.PathError{Op: "remove", Path: cleanPath, Err: os.ErrNotExist}
	}
	if existErr != nil {
		return existErr
	}
	existing.close()

	parentDir, parentMount, err := v.openOrCopyUpDir(parentClean, false)
	if err != nil {
		return err
	}
	defer parentDir.Close()

	if err := parentDir.RemoveAll(base); err != nil {
		return mapHostErr(err)
	}
	if parentMount == nil && len(v.layers) > 1 {
		if lower, lerr := lookupInOverlay(fullPath, v.layers[1:]); lerr == nil {
			lower.close()
			wh, fd, cerr := parentDir.Create(whiteoutPrefix+base, unix.O_WRONLY, 0o000, 0, 0)
			if cerr != nil && !errors.Is(cerr, unix.EEXIST) {
				return mapHostErr(cerr)
			}
			if cerr == nil {
				_ = unix.Close(fd)
				wh.Close()
			}
		}
	}
	return nil
}

func ownerIDs(owner *Owner) (uint32, uint32) {
	if owner == nil {
		return 0, 0
	}
	return owner.UID, owner.GID
}

func fileModeToUnixPerm(m os.FileMode) uint16 {
	perm := uint16(m.Perm())
	if m&os.ModeSetuid != 0 {
		perm |= unix.S_ISUID
	}
	if m&os.ModeSetgid != 0 {
		perm |= unix.S_ISGID
	}
	if m&os.ModeSticky != 0 {
		perm |= unix.S_ISVTX
	}
	return perm
}

func applyModeAndMtime(f *decorfs.HostFile, perm uint16, isSymlink bool, mtime *time.Time) error {
	var opts decorfs.SetStatOptions
	if !isSymlink {
		opts.Mask |= decorfs.SetStatMode
		opts.Mode = uint32(perm & 0o7777)
	}
	if mtime != nil {
		ts := timestamp(*mtime)
		opts.Mask |= decorfs.SetStatAtime | decorfs.SetStatMtime
		opts.Atime = ts
		opts.Mtime = ts
	}
	if opts.Mask == 0 {
		return nil
	}
	_, err := f.SetStat(&opts, false)
	return err
}
