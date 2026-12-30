//go:build linux || android

package decorfs

import (
	"encoding/hex"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/foundation/go/dirent"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/foundation/go/statx"
	"golang.org/x/sys/unix"
)

// ScrubReport summarizes inconsistencies detected and repaired by Host.Scrub.
type ScrubReport struct {
	SettledLeases       int
	RemovedTempTables   int
	RestoredDAC         int
	RecoveredL2SIntents int
	RemovedOrphanBodies int
	RepairedLinks       int
	PrunedSlots         int
	CompactedBuckets    int
	CapabilityCount     uint32
}

// Repaired reports whether any inconsistency was repaired or compacted.
func (r ScrubReport) Repaired() bool {
	return r.SettledLeases > 0 || r.RemovedTempTables > 0 || r.RestoredDAC > 0 ||
		r.RecoveredL2SIntents > 0 || r.RemovedOrphanBodies > 0 || r.RepairedLinks > 0 ||
		r.PrunedSlots > 0 || r.CompactedBuckets > 0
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

// quickScrub runs at OpenHost (tryOnly=true, nonblocking) and at the start of
// Scrub (tryOnly=false for l2s intent recovery): it settles odd bucket leases
// whose owner died, deletes leftover m.new files on those buckets, restores
// interrupted DAC records, and rolls back any interrupted l2s first-conversion
// intent before clearing the conversion flag.
func (fs *Host) quickScrub(tryOnly bool) (ScrubReport, error) {
	var report ScrubReport
	var failures []error
	state := fs.store.state
	anyDAC := state.anyDACPending()
	for i := range bucketCount {
		idx := uint8(i)
		odd := state.lease(idx)&1 != 0
		dac := anyDAC && state.dacPending(idx)
		if !odd && !dac {
			continue
		}
		if odd {
			locked, err := fs.buckets[idx].tryLock()
			if err != nil {
				failures = append(failures, err)
				continue
			}
			if !locked {
				continue
			}
			report.SettledLeases++
			if err := os.Remove(fs.store.tables[idx].path + ".new"); err == nil {
				report.RemovedTempTables++
			}
			fs.buckets[idx].unlock(true)
		}
		if dac {
			if restored, err := fs.restoreDAC(idx, true); err != nil {
				failures = append(failures, err)
			} else if restored {
				report.RestoredDAC++
			}
		}
	}
	if state.l2sConverting() != 0 || fs.hasL2SIntent() {
		if err := fs.quickScrubL2S(tryOnly, &report); err != nil {
			failures = append(failures, err)
		}
	}
	return report, errors.Join(failures...)
}

func (fs *Host) quickScrubL2S(tryOnly bool, report *ScrubReport) error {
	state := fs.store.state
	fs.l2sMu.Lock()
	defer fs.l2sMu.Unlock()
	lockOp := unix.LOCK_EX
	if tryOnly {
		lockOp |= unix.LOCK_NB
	}
	if err := state.flock(lockOp); err != nil {
		if tryOnly && (errors.Is(err, unix.EWOULDBLOCK) || errors.Is(err, unix.EAGAIN)) {
			return nil
		}
		return err
	}
	defer func() { _ = state.flock(unix.LOCK_UN) }()
	recovered, cleaned, busy, err := fs.recoverL2SIntentLocked(tryOnly)
	if err != nil {
		return err
	}
	if busy {
		if state.l2sConverting() == 0 {
			state.setL2SConverting(1)
		}
		return nil
	}
	if recovered {
		report.RecoveredL2SIntents++
	}
	if state.l2sConverting() != 0 || cleaned {
		state.setL2SConverting(0)
		report.SettledLeases++
	}
	return nil
}

type scrubFence struct {
	attr        [bucketCount]uint32
	rename      uint32
	converting  uint32
	convertSeq  uint32
	intentClean bool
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

	report, err := fs.quickScrub(false)
	var failures []error
	if err != nil {
		failures = append(failures, err)
	}

	fence := scrubFence{
		rename:      fs.store.state.renameEpoch(),
		converting:  fs.store.state.l2sConverting(),
		convertSeq:  fs.store.state.l2sConvertSeq(),
		intentClean: !fs.hasL2SIntent(),
	}
	for i := range bucketCount {
		fence.attr[i] = fs.store.state.attrEpoch(uint8(i))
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
				// A partial tree walk misses live files and aliases; degrade to
				// non-destructive repair/compaction rather than pruning live data.
				scan = nil
				break
			}
		}
	}

	var afterLease [bucketCount]uint32
	var totalCaps uint32
	for i := range bucketCount {
		idx := uint8(i)
		bucketCaps, leaseAfter, bErr := fs.scrubBucket(idx, scan, &fence, &report)
		afterLease[i] = leaseAfter
		totalCaps += uint32(bucketCaps)
		if bErr != nil {
			failures = append(failures, bErr)
		}
	}
	if len(failures) == 0 {
		fs.store.state.reconcileCapTotal(&afterLease, totalCaps)
	}
	report.CapabilityCount = totalCaps
	if len(roots) > 0 && scan != nil && len(failures) == 0 &&
		fence.converting == 0 && fence.intentClean &&
		fs.store.state.renameEpoch() == fence.rename &&
		fs.store.state.l2sConverting() == 0 &&
		fs.store.state.l2sConvertSeq() == fence.convertSeq {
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
	if err := statx.Statx(unix.AT_FDCWD, canonical, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat); err != nil {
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
	readErr := dirent.ForEach(fd, nil, func(ino uint64, dType uint8, name []byte) {
		raw = append(raw, rawEntry{name: string(name), ino: ino, dType: dType})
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
			return statx.Statx(dir.FD(), entry.name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat)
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
			if err := fs.scrubRecordAlias(dir, entry.name, scan); err != nil {
				return err
			}
		}
	}
	return nil
}

func (fs *Host) scrubRecordAlias(dir *HostFile, name string, scan *scrubScan) error {
	var target string
	if err := dir.access(unix.S_IXUSR, func() error {
		var rlErr error
		target, rlErr = readlinkAt(dir.FD(), name)
		return rlErr
	}); err != nil {
		if errors.Is(err, unix.ENOENT) || errors.Is(err, unix.EINVAL) {
			return nil
		}
		return err
	}
	bucket, managed := fs.bodyIndex(target)
	if !managed {
		return nil
	}
	var bodyStat unix.Statx_t
	if err := statx.Statx(unix.AT_FDCWD, target, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &bodyStat); err != nil {
		if errors.Is(err, unix.ENOENT) {
			return nil
		}
		return err
	}
	bodyID := fileID{unix.Mkdev(bodyStat.Dev_major, bodyStat.Dev_minor), bodyStat.Ino}
	if bodyID.bucket() != bucket {
		return nil
	}
	scan.liveIDs[bodyID] = struct{}{}
	if scan.aliasCounts[bodyID] == 0 {
		scan.bodyByBucket[bucket] = append(scan.bodyByBucket[bucket], bodyID)
	}
	scan.aliasCounts[bodyID]++
	scan.bodyObjects[bodyID] = filepath.Base(target)
	return nil
}

func (fs *Host) scrubBucket(idx uint8, scan *scrubScan, fence *scrubFence, report *ScrubReport) (uint16, uint32, error) {
	var failures []error
	if fs.store.state.dacPending(idx) {
		if restored, err := fs.restoreDAC(idx, false); err != nil {
			failures = append(failures, err)
		} else if restored {
			report.RestoredDAC++
		}
	}

	b := &fs.buckets[idx]
	if err := b.lock(true); err != nil {
		failures = append(failures, err)
		return 0, 0, errors.Join(failures...)
	}
	defer b.unlock(true)

	if err := os.Remove(fs.store.tables[idx].path + ".new"); err == nil {
		report.RemovedTempTables++
	}

	canPrune := scan != nil &&
		fence.converting == 0 &&
		fence.intentClean &&
		fs.store.state.l2sConverting() == 0 &&
		fs.store.state.l2sConvertSeq() == fence.convertSeq &&
		fs.store.state.renameEpoch() == fence.rename &&
		fs.store.state.attrEpoch(idx) == fence.attr[idx]
	if canPrune {
		if err := fs.scrubBucketBodiesLocked(idx, scan, report); err != nil {
			failures = append(failures, err)
		}
	}

	table := fs.store.tables[idx]
	if err := table.attach(); err != nil {
		failures = append(failures, err)
		return 0, 0, errors.Join(failures...)
	}
	bucketCaps, dirty, seenBodies, slotErr := scrubBucketTableLocked(table, scan, canPrune, report)
	if slotErr != nil {
		failures = append(failures, slotErr)
	}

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
		tombs := m.tombs()
		if tombs > m.capacity/4 || (tombs > 0 && tombs > m.used()) || m.waste() > arenaHeadroom/2 ||
			(m.capacity > metaMinSlots && m.used()*4 < m.capacity) {
			if err := table.compact(); err != nil {
				failures = append(failures, err)
			} else {
				report.CompactedBuckets++
			}
		}
	}

	if delta := int(bucketCaps) - int(fs.store.state.bucketCap(idx)); delta != 0 {
		fs.store.state.addCap(idx, delta)
	}
	if dirty {
		fs.store.state.bumpAttr(idx)
	}
	// b.unlock(true) increments this bucket's odd write lease by 1.
	afterLease := fs.store.state.lease(idx) + 1
	return bucketCaps, afterLease, errors.Join(failures...)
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
		if err := statx.Statx(unix.AT_FDCWD, bodyPath, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat); err != nil {
			if !errors.Is(err, unix.ENOENT) {
				failures = append(failures, err)
			}
			continue
		}
		bodyID := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
		if scan.aliasCounts[bodyID] == 0 {
			if fs.store.state.l2sConverting() != 0 || fs.hasL2SIntent() {
				continue
			}
			if err := os.Remove(bodyPath); err != nil && !errors.Is(err, os.ErrNotExist) {
				failures = append(failures, err)
			} else if err == nil {
				report.RemovedOrphanBodies++
			}
		}
	}
	return errors.Join(failures...)
}

func scrubBucketTableLocked(table *bucketTable, scan *scrubScan, canPrune bool, report *ScrubReport) (uint16, bool, map[fileID]struct{}, error) {
	m := table.current()
	if m == nil {
		return 0, false, nil, nil
	}
	seenBodies := make(map[fileID]struct{})
	var bucketCaps uint16
	var live, tombs uint64
	var dirty bool
	var failures []error
	for i := range m.capacity {
		slot, st := m.readSlot(i)
		if st == slotTomb {
			tombs++
			continue
		}
		if st != slotLive {
			continue
		}
		id := fileID{dev: slot.dev, ino: slot.ino}
		if canPrune {
			if _, alive := scan.liveIDs[id]; !alive {
				m.setWaste(m.waste() + uint64(slot.blobLen))
				m.clearSlot(i)
				tombs++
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
					tombs++
					continue
				}
				m.storeSlot(i, slot)
			}
		}
		live++
		hasCap, flagsDirty, flagErr := scrubSyncSlotFlags(m, i, slot)
		if flagErr != nil {
			failures = append(failures, flagErr)
		}
		if hasCap && bucketCaps < 0xffff {
			bucketCaps++
		}
		if flagsDirty {
			dirty = true
		}
	}
	if m.used() != live {
		m.setUsed(live)
	}
	if m.tombs() != tombs {
		m.setTombs(tombs)
	}
	return bucketCaps, dirty, seenBodies, errors.Join(failures...)
}

func scrubSyncSlotFlags(m *tableMapping, index uint64, slot metaSlot) (bool, bool, error) {
	var hasCap, hasXattr bool
	if slot.blobLen > 0 {
		attrs, err := decodeAttributes(m.blob(slot.blobOff, slot.blobLen))
		if err != nil {
			// Preserve existing flags on corrupt blob instead of silently clearing them.
			return slot.has(metaFlagCap), false, err
		}
		if len(attrs) > 0 {
			hasXattr = true
			hasCap = slices.ContainsFunc(attrs, func(a attribute) bool {
				return a.name == xattrSecurityCapability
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
		return hasCap, false, nil
	}
	slot.flags = wantFlags
	m.storeSlot(index, slot)
	return hasCap, true, nil
}
