//go:build linux || android

// Package dirent decodes Linux getdents64(2) directory streams without
// per-entry heap allocations or stat calls.
package dirent

import (
	"bytes"
	"encoding/binary"
	"fmt"
	"io"

	"golang.org/x/sys/unix"
)

const (
	defaultBufSize     = 8192
	dirent64HeaderSize = 19
	minDirent64RecLen  = dirent64HeaderSize + 1
)

// ForEach rewinds dirfd and invokes handle for every directory entry other than
// "." and "..". When buf is non-empty it is reused as the getdents64 scratch
// buffer; otherwise a stack buffer is used. The name slice passed to handle is
// backed by the scratch buffer and is valid only for the duration of the call.
func ForEach(dirfd int, buf []byte, handle func(ino uint64, dType uint8, name []byte)) error {
	if err := seekStart(dirfd); err != nil {
		return err
	}
	if len(buf) == 0 {
		var stackBuf [defaultBufSize]byte
		buf = stackBuf[:]
	}
	for {
		n, err := unix.Getdents(dirfd, buf)
		if err == unix.EINTR {
			continue
		}
		if err != nil {
			return err
		}
		if n <= 0 {
			return nil
		}
		if err := parseBuffer(buf[:n], handle); err != nil {
			return err
		}
	}
}

func seekStart(fd int) error {
	for {
		_, err := unix.Seek(fd, 0, io.SeekStart)
		if err == unix.EINTR {
			continue
		}
		return err
	}
}

// parseBuffer decodes a packed slice of Linux linux_dirent64 records:
// d_ino(8) + d_off(8) + d_reclen(2) + d_type(1) + d_name[].
func parseBuffer(data []byte, handle func(ino uint64, dType uint8, name []byte)) error {
	for pos := 0; pos < len(data); {
		if pos+minDirent64RecLen > len(data) {
			return fmt.Errorf("dirent: truncated linux_dirent64 entry at offset %d/%d: %w", pos, len(data), unix.EIO)
		}
		ino := binary.LittleEndian.Uint64(data[pos : pos+8])
		reclen := int(binary.LittleEndian.Uint16(data[pos+16 : pos+18]))
		dType := data[pos+18]
		if reclen < minDirent64RecLen || pos+reclen > len(data) {
			return fmt.Errorf("dirent: invalid linux_dirent64 reclen=%d at offset %d/%d: %w", reclen, pos, len(data), unix.EIO)
		}
		name := data[pos+dirent64HeaderSize : pos+reclen]
		if nul := bytes.IndexByte(name, 0); nul >= 0 {
			name = name[:nul]
		}
		pos += reclen
		if isDotEntry(name) {
			continue
		}
		handle(ino, dType, name)
	}
	return nil
}

func isDotEntry(name []byte) bool {
	return (len(name) == 1 && name[0] == '.') || (len(name) == 2 && name[0] == '.' && name[1] == '.')
}
