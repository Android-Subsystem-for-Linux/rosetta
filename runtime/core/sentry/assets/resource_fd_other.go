//go:build !linux

package assets

import "errors"

// The guest filesystem and its FD transport run on Linux (including Android).
func (*ResourceManager) OpenFD(string) (int, error) { return -1, errors.ErrUnsupported }
