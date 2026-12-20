//go:build linux || android

package decorfs

import (
	"bytes"
	"encoding/binary"

	"golang.org/x/sys/unix"
)

const dirent64HeaderSize = 19

// forEachDirent rewinds dirfd and invokes handle for every directory entry
// other than "." and ".." by decoding linux_dirent64 records from getdents64(2).
func forEachDirent(dirfd int, handle func(ino uint64, dType uint8, name string)) error {
	if _, err := unix.Seek(dirfd, 0, unix.SEEK_SET); err != nil {
		return err
	}
	var buf [8192]byte
	for {
		n, err := unix.Getdents(dirfd, buf[:])
		if err != nil {
			return err
		}
		if n <= 0 {
			return nil
		}
		data := buf[:n]
		for len(data) > 0 {
			if len(data) < dirent64HeaderSize {
				return unix.EIO
			}
			ino := binary.LittleEndian.Uint64(data[0:8])
			reclen := int(binary.LittleEndian.Uint16(data[16:18]))
			dType := data[18]
			if reclen < dirent64HeaderSize || reclen > len(data) {
				return unix.EIO
			}
			nameBuf := data[dirent64HeaderSize:reclen]
			if nul := bytes.IndexByte(nameBuf, 0); nul >= 0 {
				nameBuf = nameBuf[:nul]
			}
			name := string(nameBuf)
			data = data[reclen:]
			if name == "." || name == ".." {
				continue
			}
			handle(ino, dType, name)
		}
	}
}
