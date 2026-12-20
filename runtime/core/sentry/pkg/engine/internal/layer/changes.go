package layer

import (
	"cmp"
	"errors"
	"os"
	"path"
	"slices"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/sentry/fsimpl/decorfs"
	"github.com/moby/go-archive"
	"golang.org/x/sys/unix"
)

// Changes computes filesystem changes in the writable upper layer relative to
// the lower image layers (for docker diff).
func (v *View) Changes() ([]archive.Change, error) {
	if !v.writable {
		return nil, nil
	}
	lowers := v.layers[1:]
	var changes []archive.Change
	if err := v.diffDir(v.layers[0].file, "", false, lowers, &changes); err != nil {
		return nil, err
	}
	slices.SortFunc(changes, func(a, b archive.Change) int {
		return cmp.Compare(a.Path, b.Path)
	})
	return changes, nil
}

func (v *View) diffDir(upperDir *decorfs.HostFile, prefix string, ancestorHidden bool, lowers []layerRoot, out *[]archive.Change) error {
	entries, err := readDirSorted(upperDir)
	if err != nil {
		return err
	}
	for _, e := range entries {
		if target, ok := strings.CutPrefix(e.Name, whiteoutPrefix); ok {
			if target == "" || e.Name == opaqueMarker {
				continue
			}
			rel := path.Join("/", prefix, target)
			if !ancestorHidden && v.existsInLayers(rel, lowers) {
				*out = append(*out, archive.Change{Path: rel, Kind: archive.ChangeDelete})
			}
			continue
		}
		child, err := upperDir.Lookup(e.Name)
		if errors.Is(err, unix.ENOENT) {
			continue
		}
		if err != nil {
			return mapHostErr(err)
		}
		rel := path.Join("/", prefix, e.Name)
		var st unix.Statx_t
		if err := child.Stat(child.FD(), &st); err != nil {
			child.Close()
			return mapHostErr(err)
		}
		existedLower := !ancestorHidden && v.existsInLayers(rel, lowers)
		kind := archive.ChangeType(archive.ChangeAdd)
		if existedLower {
			kind = archive.ChangeModify
		}
		*out = append(*out, archive.Change{Path: rel, Kind: kind})

		if uint32(st.Mode)&unix.S_IFMT == unix.S_IFDIR {
			opaque := isOpaqueDir(child)
			if opaque && existedLower {
				if err := v.appendDeletedChildren(rel, child, lowers, out); err != nil {
					child.Close()
					return err
				}
			}
			err = v.diffDir(child, strings.TrimPrefix(rel, "/"), ancestorHidden || opaque, lowers, out)
		}
		child.Close()
		if err != nil {
			return err
		}
	}
	return nil
}

func (v *View) appendDeletedChildren(dirPath string, upperDir *decorfs.HostFile, lowers []layerRoot, out *[]archive.Change) error {
	lowerNode, err := v.lookupInOverlay(dirPath, lowers)
	if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOTDIR) {
		return nil
	}
	if err != nil {
		return err
	}
	defer lowerNode.close()
	if !lowerNode.isDir() {
		return nil
	}
	lowerNames, err := listOverlayDirNames(lowerNode.dirs)
	if err != nil {
		return err
	}
	upperEntries, err := readDirSorted(upperDir)
	if err != nil {
		return err
	}
	upperSet := make(map[string]struct{}, len(upperEntries))
	for _, e := range upperEntries {
		if !strings.HasPrefix(e.Name, whiteoutPrefix) {
			upperSet[e.Name] = struct{}{}
		}
	}
	for _, name := range lowerNames {
		if _, ok := upperSet[name]; !ok {
			*out = append(*out, archive.Change{Path: path.Join(dirPath, name), Kind: archive.ChangeDelete})
		}
	}
	return nil
}

func (v *View) existsInLayers(cleanPath string, layers []layerRoot) bool {
	node, err := v.lookupInOverlay(cleanPath, layers)
	if err != nil {
		return false
	}
	node.close()
	return true
}
