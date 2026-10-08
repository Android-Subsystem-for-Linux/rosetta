//go:build android && rosetta_mobile_assets

package assets

import (
	"errors"
	"io"
	"io/fs"
	"os"

	"golang.org/x/mobile/asset"
)

func (*ResourceManager) open(name string) (io.ReadSeekCloser, error) {
	file, err := asset.Open(name)
	if err != nil {
		var pathError *os.PathError
		if errors.As(err, &pathError) && pathError.Op == "open" && pathError.Err.Error() == "bad asset" {
			err = fs.ErrNotExist
		}
		return nil, &fs.PathError{Op: "open", Path: name, Err: err}
	}
	return file, nil
}
