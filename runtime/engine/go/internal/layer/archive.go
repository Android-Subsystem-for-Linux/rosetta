package layer

import (
	"archive/tar"
	"errors"
	"fmt"
	"io"
	"os"
	"path"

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
	children, err := a.v.mergedDirChildren(dirNode)
	if err != nil {
		return err
	}
	for _, mc := range children {
		childPath := path.Join(dirNode.path, mc.name)
		child, err := a.v.lookupMergedChild(dirNode, mc)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return fmt.Errorf("archiving %s: %w", childPath, err)
		}
		rel := mc.name
		if prefix != "" {
			rel = prefix + "/" + mc.name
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
