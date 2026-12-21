//go:build !linux

package assets

import "errors"

func (*ResourceManager) OpenImageFD(string) (int, error) { return -1, errors.ErrUnsupported }
