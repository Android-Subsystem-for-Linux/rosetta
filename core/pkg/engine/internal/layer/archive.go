package layer

import (
	"archive/tar"
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"slices"

	"golang.org/x/sys/unix"
)

// ExportRootfs writes an uncompressed tar of the merged rootfs (without
// whiteout markers or opaque xattrs) to w. Used by docker export.
func (v *View) ExportRootfs(w io.Writer) error {
	return v.ExportDirContents("/", w)
}

// ExportDirContents writes an uncompressed tar of all entries inside
// containerDir (relative to containerDir, without a root "." header) to w.
func (v *View) ExportDirContents(containerDir string, w io.Writer) (retErr error) {
	node, err := v.resolve(containerDir, true)
	if err != nil {
		return err
	}
	defer node.close()
	if !node.isDir() {
		return unix.ENOTDIR
	}
	tw := tar.NewWriter(w)
	defer func() {
		if closeErr := tw.Close(); closeErr != nil && retErr == nil {
			retErr = closeErr
		}
	}()
	arch := &viewArchiver{v: v, tw: tw, links: make(map[inodeID]string)}
	return arch.walkMergedDir(node, "")
}

// ArchivePath writes an uncompressed tar of containerPath to w following
// docker cp archive semantics:
//   - a single file/symlink is archived as its base name;
//   - a directory "/a/b" or "/a/b/" is archived under "b/";
//   - a directory "/a/b/." or "/" is archived with its contents at top level.
func (v *View) ArchivePath(containerPath string, w io.Writer) (retErr error) {
	node, err := v.resolve(containerPath, false)
	if err != nil {
		return err
	}
	defer node.close()

	tw := tar.NewWriter(w)
	defer func() {
		if closeErr := tw.Close(); closeErr != nil && retErr == nil {
			retErr = closeErr
		}
	}()
	arch := &viewArchiver{v: v, tw: tw, links: make(map[inodeID]string)}

	base := path.Base(containerPath)
	if !node.isDir() {
		return arch.writeNode(node, base)
	}
	if base == "/" || base == "." {
		return arch.walkMergedDir(node, "")
	}
	if err := arch.writeHeader(node, base+"/", tar.TypeDir, "", 0); err != nil {
		return err
	}
	return arch.walkMergedDir(node, base)
}

type viewArchiver struct {
	v     *View
	tw    *tar.Writer
	links map[inodeID]string
}

func (a *viewArchiver) walkMergedDir(dirNode *resolvedNode, prefix string) error {
	names, err := a.v.mergedDirNames(dirNode)
	if err != nil {
		return err
	}
	for _, name := range names {
		childPath := path.Join(dirNode.path, name)
		child, err := a.v.lookupNoFollow(childPath)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return fmt.Errorf("archiving %s: %w", childPath, err)
		}
		rel := name
		if prefix != "" {
			rel = prefix + "/" + name
		}
		err = a.writeNode(child, rel)
		child.close()
		if err != nil {
			return fmt.Errorf("archiving %s: %w", childPath, err)
		}
	}
	return nil
}

func (a *viewArchiver) writeNode(node *resolvedNode, rel string) error {
	fileType := uint32(node.stat.Mode) & unix.S_IFMT
	switch fileType {
	case unix.S_IFSOCK:
		return nil
	case unix.S_IFDIR:
		if err := a.writeHeader(node, rel+"/", tar.TypeDir, "", 0); err != nil {
			return err
		}
		return a.walkMergedDir(node, rel)
	case unix.S_IFLNK:
		target, err := node.file.Readlink()
		if err != nil {
			return mapHostErr(err)
		}
		return a.writeHeader(node, rel, tar.TypeSymlink, target, 0)
	case unix.S_IFREG:
		if linked, err := a.writeHardlinkIfSeen(node, rel); linked || err != nil {
			return err
		}
		return a.writeRegular(node, rel)
	case unix.S_IFIFO:
		if linked, err := a.writeHardlinkIfSeen(node, rel); linked || err != nil {
			return err
		}
		return a.writeHeader(node, rel, tar.TypeFifo, "", 0)
	case unix.S_IFCHR, unix.S_IFBLK:
		if linked, err := a.writeHardlinkIfSeen(node, rel); linked || err != nil {
			return err
		}
		tf := byte(tar.TypeChar)
		if fileType == unix.S_IFBLK {
			tf = tar.TypeBlock
		}
		return a.writeHeader(node, rel, tf, "", 0)
	default:
		return fmt.Errorf("unsupported file mode %#o", node.stat.Mode)
	}
}

func (a *viewArchiver) writeHeader(node *resolvedNode, name string, typeflag byte, linkname string, size int64) error {
	_, paxRecords, err := readXattrs(node.file)
	if err != nil {
		return err
	}
	mode := int64(node.stat.Mode & 0o7777)
	if typeflag == tar.TypeSymlink {
		mode = 0o777
	}
	hdr := &tar.Header{
		Name:       name,
		Typeflag:   typeflag,
		Linkname:   linkname,
		Size:       size,
		Mode:       mode,
		Uid:        int(node.stat.Uid),
		Gid:        int(node.stat.Gid),
		ModTime:    statTime(node.stat.Mtime),
		AccessTime: statTime(node.stat.Atime),
		Devmajor:   int64(node.stat.Rdev_major),
		Devminor:   int64(node.stat.Rdev_minor),
		Format:     tar.FormatPAX,
		PAXRecords: paxRecords,
	}
	return a.tw.WriteHeader(hdr)
}

func (a *viewArchiver) writeRegular(node *resolvedNode, rel string) error {
	size := int64(node.stat.Size)
	if size == 0 {
		return a.writeHeader(node, rel, tar.TypeReg, "", 0)
	}
	fd, err := node.file.Open(unix.O_RDONLY)
	if err != nil {
		return mapHostErr(err)
	}
	data := os.NewFile(uintptr(fd), rel)
	defer func() { _ = data.Close() }()
	if err := a.writeHeader(node, rel, tar.TypeReg, "", size); err != nil {
		return err
	}
	_, err = io.CopyN(a.tw, data, size)
	return err
}

func (a *viewArchiver) writeHardlinkIfSeen(node *resolvedNode, rel string) (bool, error) {
	if node.stat.Nlink <= 1 {
		return false, nil
	}
	id := inodeID{dev: unix.Mkdev(node.stat.Dev_major, node.stat.Dev_minor), ino: node.stat.Ino}
	if first, seen := a.links[id]; seen {
		hdr := &tar.Header{
			Name:       rel,
			Typeflag:   tar.TypeLink,
			Linkname:   first,
			Mode:       int64(node.stat.Mode & 0o7777),
			Uid:        int(node.stat.Uid),
			Gid:        int(node.stat.Gid),
			ModTime:    statTime(node.stat.Mtime),
			AccessTime: statTime(node.stat.Atime),
			Format:     tar.FormatPAX,
		}
		return true, a.tw.WriteHeader(hdr)
	}
	a.links[id] = rel
	return false, nil
}

func (v *View) mergedDirNames(dirNode *resolvedNode) ([]string, error) {
	var names []string
	if dirNode.mount != nil {
		entries, err := readDirSorted(dirNode.file)
		if err != nil {
			return nil, err
		}
		names = make([]string, 0, len(entries))
		for _, e := range entries {
			names = append(names, e.Name)
		}
	} else {
		var err error
		names, err = listOverlayDirNames(dirNode.dirs)
		if err != nil {
			return nil, err
		}
	}
	seen := make(map[string]struct{}, len(names))
	for _, n := range names {
		seen[n] = struct{}{}
	}
	for _, m := range v.mounts {
		if m.Destination == "/" || m.Destination == dirNode.path {
			continue
		}
		if path.Dir(m.Destination) == dirNode.path {
			base := path.Base(m.Destination)
			if _, ok := seen[base]; !ok {
				seen[base] = struct{}{}
				names = append(names, base)
			}
		}
	}
	slices.Sort(names)
	return names, nil
}
