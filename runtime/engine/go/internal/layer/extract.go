package layer

import (
	"archive/tar"
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"strings"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/containerd/errdefs"
	"github.com/containerd/log"
	"golang.org/x/sys/unix"
)

// ExtractOptions configures tar extraction into a container directory.
type ExtractOptions struct {
	AllowOverwriteDirWithFile bool
	ChownUID                  *int
	ChownGID                  *int
}

// ExtractToDir extracts an uncompressed tar stream r into containerDir in the
// merged view (writing to the writable upper layer or to writable bind/volume
// mounts through decorfs).
func (v *View) ExtractToDir(containerDir string, readonlyRootfs bool, opts ExtractOptions, r io.Reader) error {
	destNode, err := v.resolve(containerDir, true)
	if err != nil {
		return err
	}
	destPath := destNode.path
	destMount := destNode.mount
	isDir := destNode.isDir()
	destNode.close()
	if !isDir {
		return fmt.Errorf("extraction point is not a directory: %w", errdefs.ErrInvalidArgument)
	}
	if err := v.checkWritable(destMount, readonlyRootfs); err != nil {
		return err
	}

	ex := &viewExtractor{
		v:              v,
		destPath:       destPath,
		readonlyRootfs: readonlyRootfs,
		opts:           opts,
	}
	tr := tar.NewReader(r)
	for {
		hdr, err := tr.Next()
		if err == io.EOF {
			break
		}
		if err != nil {
			return err
		}
		if err := ex.entry(hdr, tr); err != nil {
			return fmt.Errorf("extracting %q: %w", hdr.Name, err)
		}
	}
	return ex.v.finishDirs(ex.dirs, ex.readonlyRootfs)
}

func (v *View) checkWritable(m *Mount, readonlyRootfs bool) error {
	if m != nil {
		if m.ReadOnly {
			return fmt.Errorf("mounted volume is marked read-only: %w", errdefs.ErrInvalidArgument)
		}
		return nil
	}
	if readonlyRootfs || !v.writable {
		return fmt.Errorf("container rootfs is marked read-only: %w", errdefs.ErrInvalidArgument)
	}
	return nil
}

type viewExtractor struct {
	v              *View
	destPath       string
	readonlyRootfs bool
	opts           ExtractOptions
	dirs           []deferredDir
}

func (e *viewExtractor) entry(hdr *tar.Header, r io.Reader) error {
	if hdr.Typeflag == tar.TypeXGlobalHeader {
		return nil
	}
	if hdr.Typeflag == tar.TypeChar || hdr.Typeflag == tar.TypeBlock {
		log.L.WithField("path", hdr.Name).Debug("skipping a device node during extract")
		return nil
	}
	rel := clean(hdr.Name)
	if rel == "" {
		return nil
	}
	targetPath := path.Join(e.destPath, rel)
	base := path.Base(targetPath)
	if strings.HasPrefix(base, whiteoutPrefix) {
		return fmt.Errorf("invalid whiteout name %q: %w", base, errdefs.ErrInvalidArgument)
	}

	parentDir, parentMount, resolvedParent, err := e.v.ensureWritableDir(path.Dir(targetPath), e.readonlyRootfs, nil, nil)
	if err != nil {
		return err
	}
	defer parentDir.Close()

	fullTarget := path.Join(resolvedParent, base)
	if m, _ := e.v.matchMount(fullTarget); m != nil && m.ReadOnly {
		return fmt.Errorf("mounted volume is marked read-only: %w", errdefs.ErrInvalidArgument)
	}

	existingNode, existErr := e.v.lookupNoFollow(fullTarget)
	var existed, existingIsDir bool
	if existErr == nil {
		existed = true
		existingIsDir = existingNode.isDir()
		existingNode.close()
	} else if !errors.Is(existErr, os.ErrNotExist) {
		return existErr
	}

	isNewDir := hdr.Typeflag == tar.TypeDir
	if existed && existingIsDir != isNewDir && !e.opts.AllowOverwriteDirWithFile {
		if existingIsDir {
			return fmt.Errorf("cannot overwrite directory %s with non-directory: %w", fullTarget, errdefs.ErrInvalidArgument)
		}
		return fmt.Errorf("cannot overwrite non-directory %s with directory: %w", fullTarget, errdefs.ErrInvalidArgument)
	}

	uid, gid := e.resolveOwner(hdr)
	if isNewDir && existed && existingIsDir {
		return e.mergeExistingDir(parentDir, parentMount, fullTarget, base, hdr, uid, gid)
	}
	return e.createEntry(parentDir, parentMount, fullTarget, base, existed, existingIsDir, hdr, uid, gid, r)
}

func (e *viewExtractor) resolveOwner(hdr *tar.Header) (uint32, uint32) {
	uid, gid := hdr.Uid, hdr.Gid
	if e.opts.ChownUID != nil {
		uid = *e.opts.ChownUID
	}
	if e.opts.ChownGID != nil {
		gid = *e.opts.ChownGID
	}
	return uint32(uid), uint32(gid)
}

func (e *viewExtractor) mergeExistingDir(parentDir *decorfs.HostFile, parentMount *Mount, fullTarget, base string, hdr *tar.Header, uid, gid uint32) error {
	dir, err := parentDir.Lookup(base)
	if errors.Is(err, unix.ENOENT) && parentMount == nil {
		dir, err = parentDir.Mkdir(base, 0o700, uid, gid)
	}
	if err != nil {
		return mapHostErr(err)
	}
	defer dir.Close()
	if _, err := dir.SetStat(&decorfs.SetStatOptions{Mask: decorfs.SetStatUID | decorfs.SetStatGID, UID: uid, GID: gid}, false); err != nil {
		return err
	}
	if err := setXattrs(dir, hdr); err != nil {
		return err
	}
	e.dirs = append(e.dirs, deferredDirFromHeader(fullTarget, hdr))
	return nil
}

func (e *viewExtractor) createEntry(parentDir *decorfs.HostFile, parentMount *Mount, fullTarget, base string, existed, existingIsDir bool, hdr *tar.Header, uid, gid uint32, r io.Reader) error {
	if err := parentDir.RemoveAll(base); err != nil {
		return mapHostErr(err)
	}
	if existingIsDir && hdr.Typeflag != tar.TypeDir {
		e.dirs = pruneDeferredDirs(e.dirs, fullTarget)
	}

	switch hdr.Typeflag {
	case tar.TypeDir:
		file, err := mkdirInUpper(parentDir, parentMount, base, 0o700, uid, gid, existed && !existingIsDir)
		if err != nil {
			return err
		}
		defer file.Close()
		if err := setXattrs(file, hdr); err != nil {
			return err
		}
		e.dirs = append(e.dirs, deferredDirFromHeader(fullTarget, hdr))
		return nil
	case tar.TypeLink:
		if _, err := removeWhiteout(parentDir, parentMount, base); err != nil {
			return err
		}
		linkTargetPath := path.Join(e.destPath, clean(hdr.Linkname))
		targetFile, linkErr := e.openWritableFile(linkTargetPath)
		if linkErr != nil {
			return linkErr
		}
		file, err := parentDir.Link(targetFile, base)
		targetFile.Close()
		if err != nil {
			return mapHostErr(err)
		}
		file.Close()
		return nil
	default:
		if _, err := removeWhiteout(parentDir, parentMount, base); err != nil {
			return err
		}
		return createNonDirEntry(parentDir, base, fullTarget, hdr, uid, gid, r, mapHostErr)
	}
}

func (e *viewExtractor) openWritableFile(containerPath string) (*decorfs.HostFile, error) {
	node, err := e.v.resolve(containerPath, false)
	if err != nil {
		return nil, err
	}
	if node.isDir() {
		node.close()
		return nil, mapHostErr(unix.EPERM)
	}
	if node.mount != nil {
		if node.mount.ReadOnly {
			node.close()
			return nil, fmt.Errorf("mounted volume is marked read-only: %w", errdefs.ErrInvalidArgument)
		}
		return takeNodeFile(node), nil
	}
	if len(e.v.layers) <= 1 {
		return takeNodeFile(node), nil
	}
	upper, uerr := lookupInOverlay(node.path, e.v.layers[:1])
	if uerr == nil {
		node.close()
		return takeNodeFile(upper), nil
	}
	if !errors.Is(uerr, os.ErrNotExist) {
		node.close()
		return nil, uerr
	}
	defer node.close()
	return e.copyUpFile(node)
}

func takeNodeFile(node *resolvedNode) *decorfs.HostFile {
	f := node.file
	for i := 1; i < len(node.dirs); i++ {
		node.dirs[i].Close()
	}
	node.dirs = nil
	node.file = nil
	return f
}

func (e *viewExtractor) copyUpFile(node *resolvedNode) (*decorfs.HostFile, error) {
	if node.isDir() {
		return nil, mapHostErr(unix.EPERM)
	}
	targetParent, targetMount, err := e.v.openOrCopyUpDir(path.Dir(node.path), e.readonlyRootfs)
	if err != nil {
		return nil, err
	}
	defer targetParent.Close()
	if targetMount != nil {
		return nil, fmt.Errorf("cannot copy up %s across mount boundary: %w", node.path, errdefs.ErrInvalidArgument)
	}
	targetBase := path.Base(node.path)
	if _, err := removeWhiteout(targetParent, nil, targetBase); err != nil {
		return nil, err
	}
	fileType := uint32(node.stat.Mode) & unix.S_IFMT
	perm := node.stat.Mode & 0o7777
	uid, gid := node.stat.Uid, node.stat.Gid
	dstFile, err := createCopiedNode(node, fileType, targetParent, targetBase, node.path, perm, uid, gid)
	if err != nil {
		if dstFile != nil {
			dstFile.Close()
			_ = targetParent.RemoveAll(targetBase)
		}
		return nil, mapHostErr(err)
	}
	if dstFile == nil {
		return nil, fmt.Errorf("copying up unsupported file mode %#o at %s: %w", node.stat.Mode, node.path, errdefs.ErrInvalidArgument)
	}
	if err := copyDirectXattrs(node.file, dstFile); err != nil {
		dstFile.Close()
		_ = targetParent.RemoveAll(targetBase)
		return nil, err
	}
	mtime := statTime(node.stat.Mtime)
	if err := applyModeAndMtime(dstFile, perm, fileType == unix.S_IFLNK, &mtime); err != nil {
		dstFile.Close()
		_ = targetParent.RemoveAll(targetBase)
		return nil, err
	}
	return dstFile, nil
}

func (v *View) ensureWritableDir(containerDir string, readonlyRootfs bool, owner *Owner, mtime *time.Time) (*decorfs.HostFile, *Mount, string, error) {
	parts := splitSegments(containerDir)
	curPath := "/"
	linksLeft := maxSymlinkDepth
	var curNode *resolvedNode
	defer func() {
		if curNode != nil {
			curNode.close()
		}
	}()

	for len(parts) > 0 {
		seg := parts[0]
		parts = parts[1:]
		if seg == "" || seg == "." {
			continue
		}
		if seg == ".." {
			if curNode != nil {
				curNode.close()
				curNode = nil
			}
			curPath = path.Dir(curPath)
			continue
		}
		if curNode == nil {
			var err error
			curNode, err = v.lookupNoFollow(curPath)
			if err != nil {
				return nil, nil, "", err
			}
		}
		nextPath := path.Join(curPath, seg)
		node, err := v.lookupChild(curNode, seg)
		if err == nil {
			if node.isSymlink() {
				if linksLeft <= 0 {
					node.close()
					return nil, nil, "", unix.ELOOP
				}
				linksLeft--
				target, readErr := node.file.Readlink()
				node.close()
				if readErr != nil {
					return nil, nil, "", mapHostErr(readErr)
				}
				if strings.HasPrefix(target, "/") {
					curNode.close()
					curNode = nil
					curPath = "/"
				}
				parts = append(splitSegments(target), parts...)
				continue
			}
			if !node.isDir() {
				node.close()
				return nil, nil, "", fmt.Errorf("%s is not a directory: %w", nextPath, errdefs.ErrInvalidArgument)
			}
			curNode.close()
			curNode = node
			curPath = nextPath
			continue
		}
		if !errors.Is(err, os.ErrNotExist) {
			return nil, nil, "", err
		}
		curNode.close()
		curNode = nil
		parent, parentMount, err := v.openOrCopyUpDir(curPath, readonlyRootfs)
		if err != nil {
			return nil, nil, "", err
		}
		var uid, gid uint32
		if owner != nil {
			uid, gid = owner.UID, owner.GID
		}
		created, err := mkdirInUpper(parent, parentMount, seg, 0o755, uid, gid, false)
		parent.Close()
		if err != nil {
			return nil, nil, "", err
		}
		if mtime != nil {
			ts := timestamp(*mtime)
			if _, serr := created.SetStat(&decorfs.SetStatOptions{Mask: decorfs.SetStatAtime | decorfs.SetStatMtime, Atime: ts, Mtime: ts}, false); serr != nil {
				created.Close()
				return nil, nil, "", serr
			}
		}
		created.Close()
		curPath = nextPath
	}
	if curNode != nil {
		curNode.close()
		curNode = nil
	}

	dir, mount, err := v.openOrCopyUpDir(curPath, readonlyRootfs)
	return dir, mount, curPath, err
}

func (v *View) openOrCopyUpDir(cleanPath string, readonlyRootfs bool) (*decorfs.HostFile, *Mount, error) {
	if m, rel := v.matchMount(cleanPath); m != nil {
		if m.ReadOnly {
			return nil, nil, fmt.Errorf("mounted volume is marked read-only: %w", errdefs.ErrInvalidArgument)
		}
		cur, err := v.host.Resolve(m.Source, false)
		if err != nil {
			return nil, nil, mapHostErr(err)
		}
		for _, seg := range splitSegments(rel) {
			next, err := cur.Lookup(seg)
			if errors.Is(err, unix.ENOENT) {
				next, err = cur.Mkdir(seg, 0o755, 0, 0)
			}
			cur.Close()
			if err != nil {
				return nil, nil, mapHostErr(err)
			}
			cur = next
		}
		return cur, m, nil
	}
	if readonlyRootfs || !v.writable {
		return nil, nil, fmt.Errorf("container rootfs is marked read-only: %w", errdefs.ErrInvalidArgument)
	}
	cur, err := v.host.Resolve(v.layers[0].dir, false)
	if err != nil {
		return nil, nil, mapHostErr(err)
	}
	walkPath := "/"
	for _, seg := range splitSegments(cleanPath) {
		walkPath = path.Join(walkPath, seg)
		next, err := cur.Lookup(seg)
		if errors.Is(err, unix.ENOENT) {
			mode := uint32(0o755)
			var uid, gid uint32
			lower, lerr := lookupInOverlay(walkPath, v.layers[1:])
			if lerr == nil {
				mode = uint32(lower.stat.Mode & 0o7777)
				uid, gid = lower.stat.Uid, lower.stat.Gid
			}
			next, err = mkdirInUpper(cur, nil, seg, mode, uid, gid, false)
			if err == nil && lower != nil {
				if xerr := copyDirectXattrs(lower.file, next); xerr != nil {
					next.Close()
					next = nil
					err = xerr
				} else if _, serr := next.SetStat(&decorfs.SetStatOptions{
					Mask:  decorfs.SetStatAtime | decorfs.SetStatMtime,
					Atime: timestamp(statTime(lower.stat.Atime)),
					Mtime: timestamp(statTime(lower.stat.Mtime)),
				}, false); serr != nil {
					next.Close()
					next = nil
					err = serr
				}
			}
			if lower != nil {
				lower.close()
			}
		}
		cur.Close()
		if err != nil {
			return nil, nil, mapHostErr(err)
		}
		cur = next
	}
	return cur, nil, nil
}

// removeWhiteout unlinks any OCI whiteout for name in parent when writing into
// the overlay upper layer (mount == nil) and reports whether one was removed.
func removeWhiteout(parent *decorfs.HostFile, mount *Mount, name string) (bool, error) {
	if mount != nil {
		return false, nil
	}
	err := parent.Unlink(whiteoutPrefix+name, 0)
	if err == nil {
		return true, nil
	}
	if errors.Is(err, unix.ENOENT) {
		return false, nil
	}
	return false, mapHostErr(err)
}

// mkdirInUpper removes any overlay whiteout for name, creates the directory,
// and marks it opaque when replacing a whiteout or an existing non-directory.
func mkdirInUpper(
	parent *decorfs.HostFile,
	mount *Mount,
	name string,
	mode, uid, gid uint32,
	forceOpaque bool,
) (*decorfs.HostFile, error) {
	hadWhiteout, err := removeWhiteout(parent, mount, name)
	if err != nil {
		return nil, err
	}
	dir, err := parent.Mkdir(name, mode, uid, gid)
	if err != nil {
		return nil, mapHostErr(err)
	}
	if hadWhiteout || (mount == nil && forceOpaque) {
		if err := dir.SetXattr(OpaqueXattr, "y", 0); err != nil {
			dir.Close()
			return nil, err
		}
	}
	return dir, nil
}

func (v *View) finishDirs(dirs []deferredDir, readonlyRootfs bool) error {
	return finishDeferredDirs(dirs, func(p string) (*decorfs.HostFile, bool, error) {
		dir, _, err := v.openOrCopyUpDir(p, readonlyRootfs)
		return dir, true, err
	})
}
