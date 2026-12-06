//go:build android && rosetta_mobile_assets

package assets

import (
	"io"
	"io/fs"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	"golang.org/x/mobile/asset"
	"google.golang.org/protobuf/proto"
)

func (m *ResourceManager) readDir(name string) ([]Entry, error) {
	data, err := m.apk.ReadDir(name)
	if err != nil {
		return nil, &fs.PathError{Op: "readdir", Path: name, Err: err}
	}
	var dir hostedpb.AssetDirectory
	if err := proto.Unmarshal(data, &dir); err != nil {
		return nil, err
	}
	entries := make([]Entry, 0, len(dir.Entries))
	for _, child := range dir.Entries {
		mode := fs.FileMode(0o444)
		if child.Directory {
			mode = fs.ModeDir | 0o555
		}
		entries = append(entries, Entry{Name: child.Name, Size: child.Size, Mode: mode})
	}
	return entries, nil
}

func (*ResourceManager) open(name string) (io.ReadCloser, error) {
	return asset.Open(name)
}
