//go:build !rosetta_mobile_assets

package assets

import (
	"embed"
	"io"
)

//go:embed all:files
var packagedResources embed.FS

func (*ResourceManager) readDir(name string) ([]Entry, error) {
	children, err := packagedResources.ReadDir("files/" + name)
	if err != nil {
		return nil, err
	}
	entries := make([]Entry, 0, len(children))
	for _, child := range children {
		info, err := child.Info()
		if err != nil {
			return nil, err
		}
		entries = append(entries, Entry{Name: child.Name(), Mode: child.Type() | 0o444, Size: info.Size()})
	}
	return entries, nil
}

func (*ResourceManager) open(name string) (io.ReadCloser, error) {
	return packagedResources.Open("files/" + name)
}
