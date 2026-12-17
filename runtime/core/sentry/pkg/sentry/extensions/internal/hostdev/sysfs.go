//go:build linux || android

package hostdev

import "gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"

// EnsureSysfsDir ensures *root is initialized and walks/creates first/rest,
// returning the leaf directory with non-nil Dirs and Symlinks maps.
func EnsureSysfsDir(root *map[string]*sys.CustomDir, first string, rest ...string) *sys.CustomDir {
	m := root
	var dir *sys.CustomDir
	for i := range len(rest) + 1 {
		name := first
		if i > 0 {
			name = rest[i-1]
		}
		if *m == nil {
			*m = make(map[string]*sys.CustomDir)
		}
		dir = (*m)[name]
		if dir == nil {
			dir = &sys.CustomDir{}
			(*m)[name] = dir
		}
		m = &dir.Dirs
	}
	if dir.Dirs == nil {
		dir.Dirs = make(map[string]*sys.CustomDir)
	}
	if dir.Symlinks == nil {
		dir.Symlinks = make(map[string]string)
	}
	return dir
}

// EnsureVirtualSysfsDir initializes custom's top-level maps (Devices, Class,
// Bus, DevChar) and ensures /sys/devices/<group> (e.g. "virtual" or "platform")
// exists with non-nil Dirs and Symlinks maps.
func EnsureVirtualSysfsDir(custom *sys.CustomSysfs, group string) *sys.CustomDir {
	if custom.Class == nil {
		custom.Class = make(map[string]*sys.CustomDir)
	}
	if custom.Bus == nil {
		custom.Bus = make(map[string]*sys.CustomDir)
	}
	if custom.DevChar == nil {
		custom.DevChar = make(map[string]string)
	}
	return EnsureSysfsDir(&custom.Devices, group)
}
