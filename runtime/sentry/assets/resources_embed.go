//go:build !rosetta_mobile_assets

package assets

import (
	"embed"
	"io"
	"io/fs"
)

//go:embed all:mnt
var packagedResources embed.FS

func (m *ResourceManager) readDir(name string) ([]Entry, error) {
	children, err := packagedResources.ReadDir(name)
	if err != nil {
		return nil, err
	}
	entries := make([]Entry, 0, len(children))
	for _, child := range children {
		info, err := child.Info()
		if err != nil {
			return nil, err
		}
		mode := fs.FileMode(0o444)
		if child.IsDir() {
			mode = fs.ModeDir | 0o555
		}
		entries = append(entries, Entry{Name: child.Name(), Mode: mode, Size: info.Size()})
	}
	return entries, nil
}

func (*ResourceManager) readFile(name string) ([]byte, error) {
	return packagedResources.ReadFile(name)
}

func (*ResourceManager) open(name string) (io.ReadCloser, error) {
	return packagedResources.Open(name)
}
