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
	arch := &viewArchiver{v: v, tarPacker: newTarPacker(tw, nil, mapHostErr)}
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
	arch := &viewArchiver{v: v, tarPacker: newTarPacker(tw, nil, mapHostErr)}

	base := path.Base(containerPath)
	if !node.isDir() {
		return arch.writeNode(node, base)
	}
	if base == "/" || base == "." {
		return arch.walkMergedDir(node, "")
	}
	if _, err := arch.writeDirHeader(node.file, &node.stat, base+"/"); err != nil {
		return err
	}
	return arch.walkMergedDir(node, base)
}

type viewArchiver struct {
	v *View
	tarPacker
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
	return a.writeEntry(node.file, &node.stat, rel, func(bool) error {
		return a.walkMergedDir(node, rel)
	})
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
