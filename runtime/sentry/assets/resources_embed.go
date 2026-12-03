//go:build !rosetta_mobile_assets

package assets

import (
	"embed"
	"io"
	"io/fs"
	"path"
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
		} else {
			exec, err := m.isExecutableEmbedded(path.Join(name, child.Name()))
			if err != nil {
				return nil, err
			}
			if exec {
				mode = 0o555
			}
		}
		entries = append(entries, Entry{Name: child.Name(), Mode: mode, Size: info.Size()})
	}
	return entries, nil
}

func (*ResourceManager) isExecutableEmbedded(name string) (bool, error) {
	f, err := packagedResources.Open(name)
	if err != nil {
		return false, err
	}
	defer func() { _ = f.Close() }()
	var header [4]byte
	n, err := io.ReadFull(f, header[:])
	if err != nil && err != io.EOF && err != io.ErrUnexpectedEOF {
		return false, err
	}
	return (n >= 4 && header[0] == 0x7f && header[1] == 'E' && header[2] == 'L' && header[3] == 'F') ||
		(n >= 2 && header[0] == '#' && header[1] == '!'), nil
}

func (*ResourceManager) open(name string) (io.ReadCloser, error) {
	return packagedResources.Open(name)
}
