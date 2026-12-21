//go:build linux || android

package decorfs

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	"golang.org/x/sys/unix"
)

type dacRecord struct {
	id    fileID
	added uint32
	path  string
}

func (fs *Host) dacHook(point string, id fileID) {
	if fs.onDAC != nil {
		fs.onDAC(point, id)
	}
}

func (fs *Host) dacPath(bucket uint8) string {
	return filepath.Join(fs.buckets[bucket].path, "dac")
}

func formatDACRecords(records []dacRecord) []byte {
	var b strings.Builder
	for i, rec := range records {
		if i > 0 {
			b.WriteByte(0)
		}
		fmt.Fprintf(&b, "%d\n%d\n%d\n%s", rec.id.dev, rec.id.ino, rec.added, rec.path)
	}
	return []byte(b.String())
}

func parseDACRecords(data []byte) []dacRecord {
	var records []dacRecord
	for _, chunk := range strings.Split(string(data), "\x00") {
		if chunk == "" {
			continue
		}
		lines := strings.SplitN(chunk, "\n", 4)
		if len(lines) != 4 {
			continue
		}
		dev, err1 := strconv.ParseUint(lines[0], 10, 64)
		ino, err2 := strconv.ParseUint(lines[1], 10, 64)
		added, err3 := strconv.ParseUint(lines[2], 10, 32)
		targetPath := lines[3]
		if err1 != nil || err2 != nil || err3 != nil || !filepath.IsAbs(targetPath) {
			continue
		}
		records = append(records, dacRecord{
			id:    fileID{dev: dev, ino: ino},
			added: uint32(added),
			path:  targetPath,
		})
	}
	return records
}

func (fs *Host) writeDACRecords(bucket uint8, records []dacRecord) error {
	if len(records) == 0 {
		return fs.clearDAC(bucket)
	}
	dst := fs.dacPath(bucket)
	tmp := dst + ".tmp"
	if err := os.WriteFile(tmp, formatDACRecords(records), 0o600); err != nil {
		return err
	}
	if err := os.Rename(tmp, dst); err != nil {
		_ = os.Remove(tmp)
		return err
	}
	fs.store.state.setDACPending(bucket, true)
	return nil
}

// pushDAC appends a temporary mode widening to bucket's active DAC stack and
// persists all active records so nested widenings in the same bucket never
// clobber each other's crash-recovery journal. Caller holds bucket's EX lease.
func (fs *Host) pushDAC(bucket uint8, id fileID, added uint32, path string) error {
	if path == "" {
		return nil
	}
	b := &fs.buckets[bucket]
	rec := dacRecord{id: id, added: added, path: path}
	b.dacStack = append(b.dacStack, rec)
	if err := fs.writeDACRecords(bucket, b.dacStack); err != nil {
		b.dacStack = b.dacStack[:len(b.dacStack)-1]
		return err
	}
	return nil
}

// popDAC removes one temporary mode widening from bucket's active DAC stack
// and either rewrites the remaining records or clears the DAC journal once
// empty. Caller holds bucket's EX lease.
func (fs *Host) popDAC(bucket uint8, id fileID, added uint32, path string) error {
	if path == "" {
		return nil
	}
	b := &fs.buckets[bucket]
	for i := len(b.dacStack) - 1; i >= 0; i-- {
		rec := b.dacStack[i]
		if rec.id == id && rec.added == added && rec.path == path {
			b.dacStack = append(b.dacStack[:i], b.dacStack[i+1:]...)
			break
		}
	}
	return fs.writeDACRecords(bucket, b.dacStack)
}

// clearDAC removes bucket's temporary DAC journal after mode restoration.
// Caller holds the bucket's exclusive lease.
func (fs *Host) clearDAC(bucket uint8) error {
	err := os.Remove(fs.dacPath(bucket))
	if errors.Is(err, os.ErrNotExist) {
		err = nil
	}
	fs.store.state.setDACPending(bucket, false)
	return err
}

// restoreDAC repairs an interrupted temporary DAC widening for idx, acquiring
// any additional restricted-ancestor buckets in strict ascending order.
func (fs *Host) restoreDAC(idx uint8, tryOnly bool) (bool, error) {
	held := []uint8{idx}
	for {
		var unlock func()
		var err error
		if tryOnly {
			var ok bool
			unlock, ok, err = fs.tryAcquireBuckets(held...)
			if err != nil || !ok {
				return false, err
			}
		} else {
			unlock, err = fs.acquireBuckets(true, held...)
			if err != nil {
				return false, err
			}
		}
		restored, err := fs.restoreDACLocked(idx, held)
		unlock()
		var orderErr bucketLockOrderError
		if !errors.As(err, &orderErr) {
			return restored, err
		}
		held = append(held, orderErr.bucket)
	}
}

// restoreDACLocked repairs an interrupted temporary DAC widening for bucket.
// Caller holds exclusive leases for every bucket in held (including bucket)
// and fs.lifetime.RLock.
func (fs *Host) restoreDACLocked(bucket uint8, held []uint8) (bool, error) {
	data, err := os.ReadFile(fs.dacPath(bucket))
	if errors.Is(err, os.ErrNotExist) {
		fs.store.state.setDACPending(bucket, false)
		return false, nil
	}
	if err != nil {
		return false, err
	}
	records := parseDACRecords(data)
	if len(records) == 0 {
		return false, fs.clearDAC(bucket)
	}
	// Preserve pending recovery records on bucket's dacStack while opening
	// restricted paths so widening an ancestor in the same bucket cannot
	// overwrite or clear them before restoration finishes.
	b := &fs.buckets[bucket]
	prevStack := b.dacStack
	b.dacStack = append([]dacRecord(nil), records...)
	defer func() { b.dacStack = prevStack }()

	restoredAny := false
	for _, rec := range records {
		file, err := fs.openRestrictedPath(rec.path, held, false)
		if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOENT) || errors.Is(err, unix.ENOTDIR) {
			continue
		}
		if err != nil {
			return restoredAny, err
		}
		if file.id != rec.id {
			file.Close()
			continue
		}
		var current unix.Statx_t
		statErr := file.rawStat(file.FD(), &current)
		if statErr != nil {
			file.Close()
			return restoredAny, statErr
		}
		if uint32(current.Mode)&rec.added != 0 {
			if err := file.chmodLocked(uint32(current.Mode) & 0o7777 &^ rec.added); err != nil {
				file.Close()
				return restoredAny, err
			}
		}
		file.Close()
		restoredAny = true
	}
	return restoredAny, fs.clearDAC(bucket)
}
