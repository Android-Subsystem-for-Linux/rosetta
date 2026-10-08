//go:build !rosetta_mobile_assets

package assets

import (
	"embed"
	"io"
	"io/fs"
)

//go:embed files
var packagedResources embed.FS

func (*ResourceManager) open(name string) (io.ReadSeekCloser, error) {
	file, err := packagedResources.Open("files/" + name)
	if err != nil {
		return nil, &fs.PathError{Op: "open", Path: name, Err: fs.ErrNotExist}
	}
	stream, ok := file.(io.ReadSeekCloser)
	if !ok {
		_ = file.Close()
		return nil, &fs.PathError{Op: "open", Path: name, Err: fs.ErrInvalid}
	}
	return stream, nil
}
