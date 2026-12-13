//go:build linux || android

package decorfs

import (
	"encoding/hex"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fsutil"
	"gvisor.dev/gvisor/pkg/hostcompat"
)

// ScrubReport summarizes inconsistencies detected and repaired by Host.Scrub.
type ScrubReport struct {
	SettledLeases       int
	RemovedTempTables   int
	RestoredDAC         int
	RemovedOrphanBodies int
	RepairedLinks       int
	PrunedSlots         int
	CompactedBuckets    int
	CapabilityCount     uint32
}

// Repaired reports whether any inconsistency was repaired or compacted.
func (r ScrubReport) Repaired() bool {
	return r.SettledLeases > 0 || r.RemovedTempTables > 0 || r.RestoredDAC > 0 ||
		r.RemovedOrphanBodies > 0 || r.RepairedLinks > 0 || r.PrunedSlots > 0 || r.CompactedBuckets > 0
}

// NeedsScrub reports whether the host state recovered from an interrupted
// writer at open time or has not completed a full Scrub within interval.
func (fs *Host) NeedsScrub(interval time.Duration) bool {
	if fs.recoveredDirty {
		return true
	}
	last := fs.store.state.lastScrub()
	if last == 0 {
		fs.store.state.setLastScrub(time.Now().Unix())
		return false
	}
	return time.Since(time.Unix(last, 0)) >= interval
}

func (fs *Host) dacPath(bucket uint8) string {
	return filepath.Join(fs.buckets[bucket].path, "dac")
}

// writeDAC records a temporary mode widening for bucket before chmod runs.
// Caller holds the bucket's exclusive lease.
func (fs *Host) writeDAC(bucket uint8, id fileID, added uint32, path string) error {
	if path == "" {
		return nil
	}
	payload := fmt.Sprintf("%d\n%d\n%d\n%s", id.dev, id.ino, added, path)
	if err := os.WriteFile(fs.dacPath(bucket), []byte(payload), 0o600); err != nil {
		return err
	}
	fs.store.state.setDACPending(bucket, true)
	return nil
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

// restoreDACLocked repairs an interrupted temporary DAC widening for bucket.
// Caller holds bucket's exclusive lease and fs.lifetime.RLock.
func (fs *Host) restoreDACLocked(bucket uint8) (bool, error) {
	data, err := os.ReadFile(fs.dacPath(bucket))
	if errors.Is(err, os.ErrNotExist) {
		fs.store.state.setDACPending(bucket, false)
		return false, nil
	}
	if err != nil {
		return false, err
	}
	lines := strings.SplitN(string(data), "\n", 4)
	if len(lines) != 4 {
		return false, fs.clearDAC(bucket)
	}
	dev, err1 := strconv.ParseUint(lines[0], 10, 64)
	ino, err2 := strconv.ParseUint(lines[1], 10, 64)
	added, err3 := strconv.ParseUint(lines[2], 10, 32)
	targetPath := lines[3]
	if err1 != nil || err2 != nil || err3 != nil || !filepath.IsAbs(targetPath) {
		return false, fs.clearDAC(bucket)
	}
	file, err := fs.openRestrictedPath(targetPath, int(bucket))
	if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOENT) || errors.Is(err, unix.ENOTDIR) {
		return false, fs.clearDAC(bucket)
	}
	if err != nil {
		return false, err
	}
	defer file.Close()
	if file.id != (fileID{dev: dev, ino: ino}) {
		return false, fs.clearDAC(bucket)
	}
	var current unix.Statx_t
	if err := file.rawStat(file.FD(), &current); err != nil {
		return false, err
	}
	if uint32(current.Mode)&uint32(added) != 0 {
		if err := file.chmodLocked(uint32(current.Mode) & 0o7777 &^ uint32(added)); err != nil {
			return false, err
		}
	}
	return true, fs.clearDAC(bucket)
}

// quickScrub runs at OpenHost without blocking live peers: it clears dead
// conversion flags, settles odd bucket leases whose owner died, deletes
// leftover m.new files on those buckets, and restores interrupted DAC records.
func (fs *Host) quickScrub() (ScrubReport, error) {
	var report ScrubReport
	var failures []error
	state := fs.store.state
	if state.l2sConverting() != 0 {
		fs.l2sMu.Lock()
		if err := state.flock(unix.LOCK_EX | unix.LOCK_NB); err == nil {
			state.setL2SConverting(0)
			report.SettledLeases++
			_ = state.flock(unix.LOCK_UN)
		}
		fs.l2sMu.Unlock()
	}
	anyDAC := state.anyDACPending()
	for i := range bucketCount {
		idx := uint8(i)
		odd := state.lease(idx)&1 != 0
		dac := anyDAC && state.dacPending(idx)
		if !odd && !dac {
			continue
		}
		locked, err := fs.buckets[idx].tryLock()
		if err != nil {
			failures = append(failures, err)
			continue
		}
		if !locked {
			continue
		}
		if odd {
			report.SettledLeases++
			if err := os.Remove(fs.store.tables[idx].path + ".new"); err == nil {
				report.RemovedTempTables++
			}
		}
		if dac {
			if restored, err := fs.restoreDACLocked(idx); err != nil {
				failures = append(failures, err)
			} else if restored {
				report.RestoredDAC++
			}
		}
		fs.buckets[idx].unlock(true)
	}
	return report, errors.Join(failures...)
}

type scrubScan struct {
	liveIDs      map[fileID]struct{}
	aliasCounts  map[fileID]uint32
	bodyObjects  map[fileID]string
	bodyByBucket [bucketCount][]fileID
}

// Scrub performs a btrfs/zfs-style consistency scan and repair across all 256
// buckets. When roots are provided, Scrub walks those trees to detect and
// remove orphaned l2s backing objects, repair drifted l2s link counts, prune
// dead metadata slots, recount security.capability indices, and compact
// fragmented bucket tables. Buckets mutated concurrently during the walk skip
// destructive pruning for that pass while still settling leases and recounting
// capabilities safely.
func (fs *Host) Scrub(roots ...string) (ScrubReport, error) {
	fs.lifetime.RLock()
	if fs.closed {
		fs.lifetime.RUnlock()
		return ScrubReport{}, unix.EBADF
	}
	defer fs.lifetime.RUnlock()

	report, err := fs.quickScrub()
	var failures []error
	if err != nil {
		failures = append(failures, err)
	}

	var beforeAttr [bucketCount]uint32
	for i := range bucketCount {
		beforeAttr[i] = fs.store.state.attrEpoch(uint8(i))
	}

	var scan *scrubScan
	if len(roots) > 0 {
		scan = &scrubScan{
			liveIDs:     make(map[fileID]struct{}),
			aliasCounts: make(map[fileID]uint32),
			bodyObjects: make(map[fileID]string),
		}
		for _, root := range roots {
			if err := fs.scrubWalkRoot(root, scan); err != nil {
				failures = append(failures, err)
			}
		}
	}

	var totalCaps uint32
	for i := range bucketCount {
		idx := uint8(i)
		bucketCaps, bErr := fs.scrubBucket(idx, scan, beforeAttr[idx], &report)
		totalCaps += uint32(bucketCaps)
		if bErr != nil {
			failures = append(failures, bErr)
		}
	}
	fs.store.state.setCapTotal(totalCaps)
	report.CapabilityCount = totalCaps
	if len(roots) > 0 && len(failures) == 0 {
		fs.store.state.setLastScrub(time.Now().Unix())
		fs.recoveredDirty = false
	}
	return report, errors.Join(failures...)
}

func (fs *Host) scrubWalkRoot(root string, scan *scrubScan) error {
	canonical, err := filepath.EvalSymlinks(root)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	if fs.private(canonical) {
		return nil
	}
	var stat unix.Statx_t
	if err := hostcompat.Statx(unix.AT_FDCWD, canonical, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat); err != nil {
		if errors.Is(err, unix.ENOENT) {
			return nil
		}
		return err
	}
	id := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
	scan.liveIDs[id] = struct{}{}
	if uint32(stat.Mode)&unix.S_IFMT != unix.S_IFDIR {
		return nil
	}
	fd, err := unix.Open(canonical, unix.O_PATH|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		if errors.Is(err, unix.ENOENT) {
			return nil
		}
		return err
	}
	dir, err := fs.newFile(fd, false)
	if err != nil {
		return err
	}
	defer dir.Close()
	return fs.scrubWalkDir(dir, scan)
}

func (fs *Host) scrubWalkDir(dir *HostFile, scan *scrubScan) error {
	fd, err := dir.Open(unix.O_RDONLY | unix.O_DIRECTORY)
	if errors.Is(err, unix.ENOENT) {
		return nil
	}
	if err != nil {
		return err
	}
	type rawEntry struct {
		name  string
		ino   uint64
		dType uint8
	}
	var raw []rawEntry
	readErr := fsutil.ForEachDirent(fd, func(ino uint64, _ int64, dType uint8, name string, _ uint16) {
		if name != "." && name != ".." {
			raw = append(raw, rawEntry{name: name, ino: ino, dType: dType})
		}
	})
	_ = unix.Close(fd)
	if readErr != nil {
		return readErr
	}
	for _, entry := range raw {
		if dir.hidden(entry.name) {
			continue
		}
		if entry.dType != unix.DT_DIR && entry.dType != unix.DT_LNK && entry.dType != unix.DT_UNKNOWN {
			scan.liveIDs[fileID{dev: dir.id.dev, ino: entry.ino}] = struct{}{}
			continue
		}
		var stat unix.Statx_t
		err := dir.access(unix.S_IXUSR, func() error {
			return hostcompat.Statx(dir.FD(), entry.name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat)
		})
		if errors.Is(err, unix.ENOENT) {
			continue
		}
		if err != nil {
			return err
		}
		id := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
		scan.liveIDs[id] = struct{}{}
		switch uint32(stat.Mode) & unix.S_IFMT {
		case unix.S_IFDIR:
			var subFD int
			err := dir.access(unix.S_IXUSR, func() error {
				var openErr error
				subFD, openErr = unix.Openat(dir.FD(), entry.name, unix.O_PATH|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
				return openErr
			})
			if errors.Is(err, unix.ENOENT) || errors.Is(err, unix.ENOTDIR) {
				continue
			}
			if err != nil {
				return err
			}
			sub, err := fs.newFile(subFD, false)
			if err != nil {
				return err
			}
			err = fs.scrubWalkDir(sub, scan)
			sub.Close()
			if err != nil {
				return err
			}
		case unix.S_IFLNK:
			fs.scrubRecordAlias(dir, entry.name, scan)
		}
	}
	return nil
}

func (fs *Host) scrubRecordAlias(dir *HostFile, name string, scan *scrubScan) {
	var target string
	if err := dir.access(unix.S_IXUSR, func() error {
		var rlErr error
		target, rlErr = readlinkAt(dir.FD(), name)
		return rlErr
	}); err != nil {
		return
	}
	bucket, managed := fs.bodyIndex(target)
	if !managed {
		return
	}
	var bodyStat unix.Statx_t
	if err := hostcompat.Statx(unix.AT_FDCWD, target, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &bodyStat); err != nil {
		return
	}
	bodyID := fileID{unix.Mkdev(bodyStat.Dev_major, bodyStat.Dev_minor), bodyStat.Ino}
	if bodyID.bucket() != bucket {
		return
	}
	scan.liveIDs[bodyID] = struct{}{}
	if scan.aliasCounts[bodyID] == 0 {
		scan.bodyByBucket[bucket] = append(scan.bodyByBucket[bucket], bodyID)
	}
	scan.aliasCounts[bodyID]++
	scan.bodyObjects[bodyID] = filepath.Base(target)
}

func (fs *Host) scrubBucket(idx uint8, scan *scrubScan, beforeAttr uint32, report *ScrubReport) (uint16, error) {
	b := &fs.buckets[idx]
	if err := b.lock(true); err != nil {
		return 0, err
	}
	defer b.unlock(true)

	var failures []error
	if fs.store.state.dacPending(idx) {
		if restored, err := fs.restoreDACLocked(idx); err != nil {
			failures = append(failures, err)
		} else if restored {
			report.RestoredDAC++
		}
	}
	if err := os.Remove(fs.store.tables[idx].path + ".new"); err == nil {
		report.RemovedTempTables++
	}

	canPrune := scan != nil && fs.store.state.attrEpoch(idx) == beforeAttr
	if canPrune {
		if err := fs.scrubBucketBodiesLocked(idx, scan, report); err != nil {
			failures = append(failures, err)
		}
	}

	table := fs.store.tables[idx]
	if err := table.attach(); err != nil {
		failures = append(failures, err)
		return 0, errors.Join(failures...)
	}
	bucketCaps, dirty, seenBodies := scrubBucketTableLocked(table, scan, canPrune, report)

	if canPrune {
		for _, bodyID := range scan.bodyByBucket[idx] {
			if _, ok := seenBodies[bodyID]; ok {
				continue
			}
			count := scan.aliasCounts[bodyID]
			if count == 0 {
				continue
			}
			row := linkCount{id: bodyID, object: scan.bodyObjects[bodyID], count: int64(count)}
			if err := fs.store.insertLink(bodyID, row); err != nil {
				failures = append(failures, err)
				continue
			}
			report.RepairedLinks++
			dirty = true
		}
	}

	if m := table.current(); m != nil {
		tombs := m.tombstones()
		if tombs > m.capacity/4 || (tombs > 0 && tombs > m.used()) || m.waste() > arenaHeadroom/2 ||
			(m.capacity > metaMinSlots && m.used()*4 < m.capacity) {
			if err := table.compact(); err != nil {
				failures = append(failures, err)
			} else {
				report.CompactedBuckets++
			}
		}
	}

	fs.store.state.setBucketCap(idx, bucketCaps)
	if dirty {
		fs.store.state.bumpAttr(idx)
	}
	return bucketCaps, errors.Join(failures...)
}

func (fs *Host) scrubBucketBodiesLocked(idx uint8, scan *scrubScan, report *ScrubReport) error {
	entries, err := os.ReadDir(fs.buckets[idx].path)
	if err != nil {
		return err
	}
	var failures []error
	for _, entry := range entries {
		name := entry.Name()
		if !isObjectName(name) {
			continue
		}
		bodyPath := filepath.Join(fs.buckets[idx].path, name)
		var stat unix.Statx_t
		if err := hostcompat.Statx(unix.AT_FDCWD, bodyPath, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat); err != nil {
			if !errors.Is(err, unix.ENOENT) {
				failures = append(failures, err)
			}
			continue
		}
		bodyID := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
		if scan.aliasCounts[bodyID] == 0 {
			if err := os.Remove(bodyPath); err != nil && !errors.Is(err, os.ErrNotExist) {
				failures = append(failures, err)
			} else {
				report.RemovedOrphanBodies++
			}
		}
	}
	return errors.Join(failures...)
}

func scrubBucketTableLocked(table *bucketTable, scan *scrubScan, canPrune bool, report *ScrubReport) (uint16, bool, map[fileID]struct{}) {
	m := table.current()
	if m == nil {
		return 0, false, nil
	}
	seenBodies := make(map[fileID]struct{})
	var bucketCaps uint16
	var dirty bool
	for i := range m.capacity {
		slot, st := m.readSlot(i)
		if st != slotLive {
			continue
		}
		id := fileID{dev: slot.dev, ino: slot.ino}
		if canPrune {
			if _, alive := scan.liveIDs[id]; !alive {
				m.setWaste(m.waste() + uint64(slot.blobLen))
				m.clearSlot(i)
				if used := m.used(); used > 0 {
					m.setUsed(used - 1)
				}
				report.PrunedSlots++
				dirty = true
				continue
			}
			actualLinks := scan.aliasCounts[id]
			if actualLinks > 0 {
				seenBodies[id] = struct{}{}
			}
			wantObj := scan.bodyObjects[id]
			if slot.links != actualLinks || (actualLinks > 0 && hex.EncodeToString(slot.object[:]) != wantObj) {
				slot.links = actualLinks
				if actualLinks == 0 {
					clear(slot.object[:])
				} else {
					copy(slot.object[:], decodeObject(wantObj))
				}
				report.RepairedLinks++
				dirty = true
				if slot.flags == 0 && slot.links == 0 && slot.blobLen == 0 {
					m.clearSlot(i)
					if used := m.used(); used > 0 {
						m.setUsed(used - 1)
					}
					continue
				}
				m.storeSlot(i, slot)
			}
		}
		hasCap, flagsDirty := scrubSyncSlotFlags(m, i, slot)
		if hasCap && bucketCaps < 0xffff {
			bucketCaps++
		}
		if flagsDirty {
			dirty = true
		}
	}
	return bucketCaps, dirty, seenBodies
}

func scrubSyncSlotFlags(m *tableMapping, index uint64, slot metaSlot) (bool, bool) {
	var hasCap, hasXattr bool
	if slot.blobLen > 0 {
		attrs, err := decodeAttributes(m.blob(slot.blobOff, slot.blobLen))
		if err == nil && len(attrs) > 0 {
			hasXattr = true
			hasCap = slices.ContainsFunc(attrs, func(a attribute) bool {
				return a.name == linux.XATTR_SECURITY_CAPABILITY
			})
		}
	}
	wantFlags := slot.flags &^ (metaFlagCap | metaFlagXattr)
	if hasXattr {
		wantFlags |= metaFlagXattr
	}
	if hasCap {
		wantFlags |= metaFlagCap
	}
	if wantFlags == slot.flags {
		return hasCap, false
	}
	slot.flags = wantFlags
	m.storeSlot(index, slot)
	return hasCap, true
}
