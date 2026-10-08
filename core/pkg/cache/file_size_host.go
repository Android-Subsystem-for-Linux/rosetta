//go:build !android

package cache

import (
	"fmt"
	"os"
)

func fileSize(file *os.File) (uint64, error) {
	info, err := file.Stat()
	if err != nil {
		return 0, err
	}
	if info.Size() < 0 {
		return 0, fmt.Errorf("cache: invalid file size")
	}
	return uint64(info.Size()), nil
}
