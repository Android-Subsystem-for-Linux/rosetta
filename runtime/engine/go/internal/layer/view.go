package layer

import (
	"cmp"
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"slices"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"
)

const maxSymlinkDepth = 40

// Mount describes a host file or directory mounted over a container rootfs.
type Mount struct {
	Destination string
	Source      string
	ReadOnly    bool
}

// StatInfo describes an entry in the merged container view.
type StatInfo struct {
	Name       string
	Size       int64
	Mode       os.FileMode
	Mtime      int64
	MtimeNsec  int64
	LinkTarget string
}

type layerRoot struct {
	dir  string
	file *decorfs.HostFile
}

// View presents a host-side merged view over an overlay layer stack (topmost
// layer first; layers[0] is the writable upper layer when writable is true)
// and optional bind/volume mounts, reading and writing through decorfs.
type View struct {
	host     *decorfs.Host
	layers   []layerRoot
	writable bool
	mounts   []Mount
}

// OpenView opens a merged View over layers (topmost first). When writable is
// true, layers[0] is treated as the writable upper layer. A read-only View
// with no layers represents an empty root directory (such as FROM scratch).
func OpenView(host *decorfs.Host, layers []string, writable bool, mounts []Mount) (*View, error) {
	if len(layers) == 0 && writable {
		return nil, fmt.Errorf("writable layer view requires at least one layer")
	}
	roots := make([]layerRoot, 0, len(layers))
	for _, dir := range layers {
		f, err := host.Resolve(dir, false)
		if err != nil {
			for _, r := range roots {
				r.file.Close()
			}
			return nil, fmt.Errorf("opening layer %s: %w", dir, err)
		}
		roots = append(roots, layerRoot{dir: dir, file: f})
	}
	sorted := make([]Mount, 0, len(mounts))
	for _, m := range mounts {
		dest := path.Clean("/" + m.Destination)
		sorted = append(sorted, Mount{Destination: dest, Source: m.Source, ReadOnly: m.ReadOnly})
	}
	// Match deepest mountpoint first.
	slices.SortFunc(sorted, func(a, b Mount) int {
		if c := cmp.Compare(len(b.Destination), len(a.Destination)); c != 0 {
			return c
		}
		return cmp.Compare(a.Destination, b.Destination)
	})
	return &View{
		host:     host,
		layers:   roots,
		writable: writable,
		mounts:   sorted,
	}, nil
}

// Close releases all pinned layer root handles.
func (v *View) Close() {
	for _, r := range v.layers {
		r.file.Close()
	}
	v.layers = nil
}

type resolvedNode struct {
	path  string // clean absolute container path
	mount *Mount
	// file is the topmost HostFile (for mounts, the resolved host entry; for
	// overlay entries, dirs[0] when directory or the winning non-dir entry).
	file *decorfs.HostFile
	// dirs holds all contributing overlay layer directories (top-to-bottom)
	// when this node is an overlay directory. dirs[0] == file.
	dirs []*decorfs.HostFile
	stat unix.Statx_t
}

func (n *resolvedNode) close() {
	if len(n.dirs) > 0 {
		for _, d := range n.dirs {
			d.Close()
		}
		n.dirs = nil
		n.file = nil
		return
	}
	if n.file != nil {
		n.file.Close()
		n.file = nil
	}
}

func (n *resolvedNode) isDir() bool {
	return uint32(n.stat.Mode)&unix.S_IFMT == unix.S_IFDIR
}

func (n *resolvedNode) isSymlink() bool {
	return uint32(n.stat.Mode)&unix.S_IFMT == unix.S_IFLNK
}

func (v *View) matchMount(cleanPath string) (*Mount, string) {
	for i := range v.mounts {
		m := &v.mounts[i]
		if m.Destination == "/" {
			return m, strings.TrimPrefix(cleanPath, "/")
		}
		if cleanPath == m.Destination {
			return m, ""
		}
		if strings.HasPrefix(cleanPath, m.Destination+"/") {
			return m, cleanPath[len(m.Destination)+1:]
		}
	}
	return nil, ""
}

func (v *View) lookupNoFollow(cleanPath string) (*resolvedNode, error) {
	if m, rel := v.matchMount(cleanPath); m != nil {
		return v.lookupInMount(cleanPath, m, rel)
	}
	return v.lookupInOverlay(cleanPath, v.layers)
}

func (v *View) lookupInMount(cleanPath string, m *Mount, rel string) (*resolvedNode, error) {
	cur, err := v.host.Resolve(m.Source, false)
	if err != nil {
		return nil, mapHostErr(err)
	}
	if rel != "" {
		for _, seg := range strings.Split(rel, "/") {
			if seg == "" || seg == "." {
				continue
			}
			next, err := cur.Lookup(seg)
			cur.Close()
			if err != nil {
				return nil, mapHostErr(err)
			}
			cur = next
		}
	}
	var stat unix.Statx_t
	if err := cur.Stat(cur.FD(), &stat); err != nil {
		cur.Close()
		return nil, mapHostErr(err)
	}
	return &resolvedNode{path: cleanPath, mount: m, file: cur, stat: stat}, nil
}

// lookupInOverlay walks cleanPath down the given layer roots without following
// symlinks. It enforces OCI whiteouts (.wh.<name>) and opaque directories.
func (v *View) lookupInOverlay(cleanPath string, roots []layerRoot) (*resolvedNode, error) {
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
		return v.rootOverlayNode(roots)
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
	for idx, seg := range segs {
		if strings.HasPrefix(seg, whiteoutPrefix) {
			closeActive()
			return nil, os.ErrNotExist
		}
		var nextDirs []*decorfs.HostFile
		var winner *decorfs.HostFile
		var winnerStat unix.Statx_t

		for _, dir := range active {
			if hasWhiteout(dir, seg) {
				break
			}
			child, err := dir.Lookup(seg)
			if errors.Is(err, unix.ENOENT) {
				continue
			}
			if err != nil {
				closeActive()
				for _, d := range nextDirs {
					d.Close()
				}
				return nil, mapHostErr(err)
			}
			var st unix.Statx_t
			if err := child.Stat(child.FD(), &st); err != nil {
				child.Close()
				closeActive()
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
		closeActive()

		if winner != nil {
			if idx < len(segs)-1 {
				winner.Close()
				return nil, unix.ENOTDIR
			}
			return &resolvedNode{path: cleanPath, file: winner, stat: winnerStat}, nil
		}
		if len(nextDirs) == 0 {
			return nil, os.ErrNotExist
		}
		if idx == len(segs)-1 {
			return &resolvedNode{path: cleanPath, file: nextDirs[0], dirs: nextDirs, stat: winnerStat}, nil
		}
		active = nextDirs
		owned = true
	}
	return nil, os.ErrNotExist
}

func (v *View) rootOverlayNode(roots []layerRoot) (*resolvedNode, error) {
	dirs := make([]*decorfs.HostFile, 0, len(roots))
	var topStat unix.Statx_t
	for i, r := range roots {
		f, err := v.host.Resolve(r.dir, false)
		if err != nil {
			for _, d := range dirs {
				d.Close()
			}
			return nil, err
		}
		if i == 0 {
			if err := f.Stat(f.FD(), &topStat); err != nil {
				f.Close()
				return nil, err
			}
		}
		dirs = append(dirs, f)
		if isOpaqueDir(f) {
			break
		}
	}
	return &resolvedNode{path: "/", file: dirs[0], dirs: dirs, stat: topStat}, nil
}

// resolve walks rawPath inside the container root, clamping ".." at "/" and
// following symlinks within the container root.
func (v *View) resolve(rawPath string, followLast bool) (*resolvedNode, error) {
	assertDir := strings.HasSuffix(rawPath, "/") || rawPath == "." || strings.HasSuffix(rawPath, "/.")
	if assertDir {
		followLast = true
	}
	parts := splitSegments(rawPath)
	curPath := "/"
	linksLeft := maxSymlinkDepth

	for len(parts) > 0 {
		seg := parts[0]
		parts = parts[1:]
		if seg == "" || seg == "." {
			continue
		}
		if seg == ".." {
			curPath = path.Dir(curPath)
			continue
		}
		nextPath := path.Join(curPath, seg)
		node, err := v.lookupNoFollow(nextPath)
		if err != nil {
			return nil, err
		}
		isLast := len(parts) == 0
		if node.isSymlink() && (!isLast || followLast) {
			if linksLeft <= 0 {
				node.close()
				return nil, unix.ELOOP
			}
			linksLeft--
			target, err := node.file.Readlink()
			node.close()
			if err != nil {
				return nil, mapHostErr(err)
			}
			if strings.HasPrefix(target, "/") {
				curPath = "/"
			}
			parts = append(splitSegments(target), parts...)
			continue
		}
		if !isLast {
			if !node.isDir() {
				node.close()
				return nil, unix.ENOTDIR
			}
			node.close()
			curPath = nextPath
			continue
		}
		if assertDir && !node.isDir() {
			node.close()
			return nil, unix.ENOTDIR
		}
		return node, nil
	}

	return v.lookupNoFollow(curPath)
}

// resolveLinkTarget evaluates a symlink at linkPath pointing to target inside
// the container root, matching symlink.FollowSymlinkInScope (including broken
// targets).
func (v *View) resolveLinkTarget(linkPath, target string) (string, error) {
	curPath := path.Dir(linkPath)
	if strings.HasPrefix(target, "/") {
		curPath = "/"
	}
	parts := splitSegments(target)
	linksLeft := maxSymlinkDepth

	for len(parts) > 0 {
		seg := parts[0]
		parts = parts[1:]
		if seg == "" || seg == "." {
			continue
		}
		if seg == ".." {
			curPath = path.Dir(curPath)
			continue
		}
		nextPath := path.Join(curPath, seg)
		node, err := v.lookupNoFollow(nextPath)
		if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOTDIR) {
			// Broken symlink: append remaining lexical segments within root.
			curPath = nextPath
			for _, rem := range parts {
				switch rem {
				case "", ".":
				case "..":
					curPath = path.Dir(curPath)
				default:
					curPath = path.Join(curPath, rem)
				}
			}
			return curPath, nil
		}
		if err != nil {
			return "", err
		}
		if node.isSymlink() {
			if linksLeft <= 0 {
				node.close()
				return "", unix.ELOOP
			}
			linksLeft--
			nextTarget, err := node.file.Readlink()
			node.close()
			if err != nil {
				return "", mapHostErr(err)
			}
			if strings.HasPrefix(nextTarget, "/") {
				curPath = "/"
			}
			parts = append(splitSegments(nextTarget), parts...)
			continue
		}
		node.close()
		curPath = nextPath
	}
	return curPath, nil
}

// ReadFile reads the file at containerPath, following symlinks inside root.
func (v *View) ReadFile(containerPath string) ([]byte, error) {
	node, err := v.resolve(containerPath, true)
	if err != nil {
		return nil, err
	}
	defer node.close()
	if node.isDir() {
		return nil, unix.EISDIR
	}
	fd, err := node.file.Open(unix.O_RDONLY)
	if err != nil {
		return nil, mapHostErr(err)
	}
	f := os.NewFile(uintptr(fd), containerPath)
	defer func() { _ = f.Close() }()
	return io.ReadAll(f)
}

// StatRootfs resolves containerPath following symlinks and reports its FileMode
// and whether it exists.
func (v *View) StatRootfs(containerPath string) (os.FileMode, bool, error) {
	node, err := v.resolve(containerPath, true)
	if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOTDIR) {
		return 0, false, nil
	}
	if err != nil {
		return 0, false, err
	}
	defer node.close()
	return UnixModeToFileMode(uint32(node.stat.Mode)), true, nil
}

// Stat returns lstat-equivalent metadata for containerPath (following symlinks
// on parent components, and on the final component only when trailing "/" or
// "/." is present), including LinkTarget resolved within the container root.
func (v *View) Stat(containerPath string) (*StatInfo, error) {
	node, err := v.resolve(containerPath, false)
	if err != nil {
		return nil, err
	}
	defer node.close()

	var linkTarget string
	if node.isSymlink() {
		raw, err := node.file.Readlink()
		if err != nil {
			return nil, mapHostErr(err)
		}
		linkTarget, err = v.resolveLinkTarget(node.path, raw)
		if err != nil {
			return nil, err
		}
	}
	return &StatInfo{
		Name:       path.Base(containerPath),
		Size:       int64(node.stat.Size),
		Mode:       UnixModeToFileMode(uint32(node.stat.Mode)),
		Mtime:      node.stat.Mtime.Sec,
		MtimeNsec:  int64(node.stat.Mtime.Nsec),
		LinkTarget: linkTarget,
	}, nil
}

// CopyDir copies the merged directory at srcPath into destDir if destDir is
// currently empty, preserving decorfs virtual owners, modes, xattrs and links.
func (v *View) CopyDir(srcPath, destDir string) error {
	existing, err := os.ReadDir(destDir)
	if err != nil {
		return err
	}
	if len(existing) != 0 {
		return nil
	}
	pr, pw := io.Pipe()
	errCh := make(chan error, 1)
	go func() {
		errCh <- v.ExportDirContents(srcPath, pw)
		_ = pw.Close()
	}()
	applyErr := Apply(v.host, destDir, pr)
	_ = pr.Close()
	exportErr := <-errCh
	return errors.Join(applyErr, exportErr)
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

func listOverlayDirNames(dirs []*decorfs.HostFile) ([]string, error) {
	seen := make(map[string]struct{})
	hidden := make(map[string]struct{})
	var names []string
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
			if _, ok := seen[e.Name]; ok {
				continue
			}
			seen[e.Name] = struct{}{}
			names = append(names, e.Name)
		}
		for _, w := range layerWhiteouts {
			hidden[w] = struct{}{}
		}
	}
	slices.Sort(names)
	return names, nil
}

func splitSegments(p string) []string {
	raw := strings.Split(p, "/")
	out := make([]string, 0, len(raw))
	for _, s := range raw {
		if s != "" && s != "." {
			out = append(out, s)
		}
	}
	return out
}

func mapHostErr(err error) error {
	if errors.Is(err, unix.ENOENT) {
		return os.ErrNotExist
	}
	return err
}

// UnixModeToFileMode converts a POSIX st_mode bitmask into Go's os.FileMode.
func UnixModeToFileMode(m uint32) os.FileMode {
	fm := os.FileMode(m & 0o777)
	switch m & unix.S_IFMT {
	case unix.S_IFDIR:
		fm |= os.ModeDir
	case unix.S_IFLNK:
		fm |= os.ModeSymlink
	case unix.S_IFIFO:
		fm |= os.ModeNamedPipe
	case unix.S_IFSOCK:
		fm |= os.ModeSocket
	case unix.S_IFCHR:
		fm |= os.ModeDevice | os.ModeCharDevice
	case unix.S_IFBLK:
		fm |= os.ModeDevice
	}
	if m&unix.S_ISUID != 0 {
		fm |= os.ModeSetuid
	}
	if m&unix.S_ISGID != 0 {
		fm |= os.ModeSetgid
	}
	if m&unix.S_ISVTX != 0 {
		fm |= os.ModeSticky
	}
	return fm
}
