package layer

import (
	"cmp"
	"errors"
	"os"
	"path"
	"slices"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"
)

// lookupChild resolves a single direct child of directory node parent without
// re-walking from "/".
func (v *View) lookupChild(parent *resolvedNode, name string) (*resolvedNode, error) {
	childPath := path.Join(parent.path, name)
	if m, rel := v.matchMount(childPath); m != nil && m != parent.mount {
		return v.lookupInMount(childPath, m, rel)
	}
	if parent.mount != nil {
		return lookupMountChild(parent.file, parent.mount, childPath, name)
	}
	return lookupOverlayChild(parent.dirs, childPath, name, true)
}

func lookupMountChild(parent *decorfs.HostFile, m *Mount, childPath, name string) (*resolvedNode, error) {
	child, err := parent.Lookup(name)
	if err != nil {
		return nil, mapHostErr(err)
	}
	var stat unix.Statx_t
	if err := child.Stat(child.FD(), &stat); err != nil {
		child.Close()
		return nil, mapHostErr(err)
	}
	return &resolvedNode{path: childPath, mount: m, file: child, stat: stat}, nil
}

func lookupOverlayChild(dirs []*decorfs.HostFile, childPath, name string, checkWhiteout bool) (*resolvedNode, error) {
	if strings.HasPrefix(name, whiteoutPrefix) {
		return nil, os.ErrNotExist
	}
	var nextDirs []*decorfs.HostFile
	var winner *decorfs.HostFile
	var winnerStat unix.Statx_t

	for _, dir := range dirs {
		if checkWhiteout && hasWhiteout(dir, name) {
			break
		}
		child, err := dir.Lookup(name)
		if errors.Is(err, unix.ENOENT) {
			continue
		}
		if err != nil {
			for _, d := range nextDirs {
				d.Close()
			}
			return nil, mapHostErr(err)
		}
		var st unix.Statx_t
		if err := child.Stat(child.FD(), &st); err != nil {
			child.Close()
			for _, d := range nextDirs {
				d.Close()
			}
			return nil, mapHostErr(err)
		}
		if uint32(st.Mode)&unix.S_IFMT != unix.S_IFDIR {
			if len(nextDirs) == 0 {
				winner = child
				winnerStat = st
			} else {
				// An upper directory shadows a lower non-directory.
				child.Close()
			}
			break
		}
		if len(nextDirs) == 0 {
			winnerStat = st
		}
		nextDirs = append(nextDirs, child)
		if isOpaqueDir(child) {
			break
		}
	}

	if winner != nil {
		return &resolvedNode{path: childPath, file: winner, stat: winnerStat}, nil
	}
	if len(nextDirs) == 0 {
		return nil, os.ErrNotExist
	}
	return &resolvedNode{path: childPath, file: nextDirs[0], dirs: nextDirs, stat: winnerStat}, nil
}

func lookupSingleOverlayChild(dir *decorfs.HostFile, childPath, name string) (*resolvedNode, error) {
	child, err := dir.Lookup(name)
	if err != nil {
		return nil, mapHostErr(err)
	}
	var st unix.Statx_t
	if err := child.Stat(child.FD(), &st); err != nil {
		child.Close()
		return nil, mapHostErr(err)
	}
	if uint32(st.Mode)&unix.S_IFMT == unix.S_IFDIR {
		return &resolvedNode{path: childPath, file: child, dirs: []*decorfs.HostFile{child}, stat: st}, nil
	}
	return &resolvedNode{path: childPath, file: child, stat: st}, nil
}

// lookupInOverlay walks cleanPath down the given layer roots without following
// symlinks. It enforces OCI whiteouts (.wh.<name>) and opaque directories.
func lookupInOverlay(cleanPath string, roots []layerRoot) (*resolvedNode, error) {
	trimmed := strings.TrimPrefix(cleanPath, "/")
	if len(roots) == 0 {
		if trimmed == "" {
			return &resolvedNode{
				path: "/",
				stat: unix.Statx_t{Mode: unix.S_IFDIR | 0o755},
			}, nil
		}
		return nil, os.ErrNotExist
	}
	if trimmed == "" {
		return rootOverlayNode(roots)
	}
	segs := strings.Split(trimmed, "/")
	// Start from borrowed root handles; only close handles opened during descent.
	active := make([]*decorfs.HostFile, len(roots))
	for i, r := range roots {
		active[i] = r.file
	}
	owned := false
	closeActive := func() {
		if owned {
			for _, f := range active {
				f.Close()
			}
		}
	}
	curPath := "/"
	for idx, seg := range segs {
		curPath = path.Join(curPath, seg)
		node, err := lookupOverlayChild(active, curPath, seg, true)
		closeActive()
		if err != nil {
			return nil, err
		}
		if idx == len(segs)-1 {
			return node, nil
		}
		if !node.isDir() {
			node.close()
			return nil, unix.ENOTDIR
		}
		active = node.dirs
		owned = true
	}
	return nil, os.ErrNotExist
}

func rootOverlayNode(roots []layerRoot) (*resolvedNode, error) {
	dirs := make([]*decorfs.HostFile, 0, len(roots))
	var topStat unix.Statx_t
	for i, r := range roots {
		if i == 0 {
			if err := r.file.Stat(r.file.FD(), &topStat); err != nil {
				return nil, mapHostErr(err)
			}
		}
		dirs = append(dirs, r.file)
		if isOpaqueDir(r.file) {
			break
		}
	}
	return &resolvedNode{path: "/", file: dirs[0], dirs: dirs, stat: topStat, borrowed: true}, nil
}

func hasWhiteout(dir *decorfs.HostFile, name string) bool {
	f, err := dir.Lookup(whiteoutPrefix + name)
	if err != nil {
		return false
	}
	f.Close()
	return true
}

func isOpaqueDir(dir *decorfs.HostFile) bool {
	val, err := dir.GetXattr(OpaqueXattr, 0)
	return err == nil && val == "y"
}

func readDirSorted(dir *decorfs.HostFile) ([]decorfs.HostDirent, error) {
	entries, err := readDirSortedRaw(dir)
	if err != nil {
		return nil, mapHostErr(err)
	}
	return entries, nil
}

func readDirSortedRaw(dir *decorfs.HostFile) ([]decorfs.HostDirent, error) {
	fd, err := dir.Open(unix.O_RDONLY | unix.O_DIRECTORY)
	if err != nil {
		return nil, err
	}
	entries, err := dir.ReadDir(fd)
	_ = unix.Close(fd)
	if err != nil {
		return nil, err
	}
	slices.SortFunc(entries, func(a, b decorfs.HostDirent) int {
		return cmp.Compare(a.Name, b.Name)
	})
	return entries, nil
}

// mergedChild records a visible child entry in a merged directory along with
// the exact overlay layer directories where it was seen during ReadDir,
// eliminating root re-walks, absent-layer lookups, and redundant whiteout probes.
type mergedChild struct {
	name      string
	dType     uint8
	firstDir  *decorfs.HostFile
	extraDirs []*decorfs.HostFile
}

func listOverlayDirChildren(dirs []*decorfs.HostFile) ([]mergedChild, error) {
	if len(dirs) == 0 {
		return nil, nil
	}
	byName := make(map[string]int)
	hidden := make(map[string]struct{})
	var children []mergedChild
	for _, dir := range dirs {
		entries, err := readDirSorted(dir)
		if err != nil {
			return nil, err
		}
		var layerWhiteouts []string
		for _, e := range entries {
			if target, ok := strings.CutPrefix(e.Name, whiteoutPrefix); ok {
				if target != "" && e.Name != opaqueMarker {
					layerWhiteouts = append(layerWhiteouts, target)
				}
				continue
			}
			if _, ok := hidden[e.Name]; ok {
				continue
			}
			if idx, ok := byName[e.Name]; ok {
				children[idx].extraDirs = append(children[idx].extraDirs, dir)
				continue
			}
			byName[e.Name] = len(children)
			children = append(children, mergedChild{name: e.Name, dType: e.Type, firstDir: dir})
		}
		for _, w := range layerWhiteouts {
			hidden[w] = struct{}{}
		}
	}
	slices.SortFunc(children, func(a, b mergedChild) int {
		return cmp.Compare(a.name, b.name)
	})
	return children, nil
}

func (v *View) mergedDirChildren(dirNode *resolvedNode) ([]mergedChild, error) {
	var children []mergedChild
	if dirNode.mount != nil {
		entries, err := readDirSorted(dirNode.file)
		if err != nil {
			return nil, err
		}
		children = make([]mergedChild, 0, len(entries))
		for _, e := range entries {
			children = append(children, mergedChild{name: e.Name, dType: e.Type, firstDir: dirNode.file})
		}
	} else {
		var err error
		children, err = listOverlayDirChildren(dirNode.dirs)
		if err != nil {
			return nil, err
		}
	}
	if len(v.mounts) == 0 {
		return children, nil
	}
	seen := make(map[string]struct{}, len(children))
	for _, c := range children {
		seen[c.name] = struct{}{}
	}
	added := false
	for _, m := range v.mounts {
		if m.Destination == "/" || m.Destination == dirNode.path {
			continue
		}
		if path.Dir(m.Destination) == dirNode.path {
			base := path.Base(m.Destination)
			if _, ok := seen[base]; !ok {
				seen[base] = struct{}{}
				children = append(children, mergedChild{name: base})
				added = true
			}
		}
	}
	if added {
		slices.SortFunc(children, func(a, b mergedChild) int {
			return cmp.Compare(a.name, b.name)
		})
	}
	return children, nil
}

func (v *View) lookupMergedChild(parent *resolvedNode, mc mergedChild) (*resolvedNode, error) {
	childPath := path.Join(parent.path, mc.name)
	if m, rel := v.matchMount(childPath); m != nil && m != parent.mount {
		return v.lookupInMount(childPath, m, rel)
	}
	if parent.mount != nil {
		return lookupMountChild(parent.file, parent.mount, childPath, mc.name)
	}
	if mc.firstDir == nil {
		return nil, os.ErrNotExist
	}
	if mc.extraDirs == nil {
		return lookupSingleOverlayChild(mc.firstDir, childPath, mc.name)
	}
	dirs := make([]*decorfs.HostFile, 0, 1+len(mc.extraDirs))
	dirs = append(dirs, mc.firstDir)
	dirs = append(dirs, mc.extraDirs...)
	return lookupOverlayChild(dirs, childPath, mc.name, false)
}

func listOverlayDirNames(dirs []*decorfs.HostFile) ([]string, error) {
	children, err := listOverlayDirChildren(dirs)
	if err != nil {
		return nil, err
	}
	names := make([]string, len(children))
	for i, c := range children {
		names[i] = c.name
	}
	return names, nil
}
