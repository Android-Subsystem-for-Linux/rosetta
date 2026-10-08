//go:build android

package cache

import (
	"fmt"
	"os"

	"github.com/AndroidGoLab/ndk/sharedmem"
)

// The service hides descriptor capacity details from Fetch clients.
func fileSize(file *os.File) (uint64, error) {
	info, err := file.Stat()
	if err != nil {
		return 0, err
	}
	if info.Mode()&os.ModeCharDevice != 0 {
		size := sharedmem.ASharedMemory_getSize(int32(file.Fd()))
		if size == 0 {
			return 0, fmt.Errorf("cache: invalid shared memory descriptor")
		}
		return size, nil
	}
	if info.Size() < 0 {
		return 0, fmt.Errorf("cache: invalid file size")
	}
	return uint64(info.Size()), nil
}
