//go:build android && arm64

package host

import (
	"bytes"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"math"
	"strconv"
	"sync"
	"time"

	"golang.org/x/sys/unix"
)

const (
	pressureReserve uint32 = 64
	pressureMerge          = 50 * time.Millisecond
	pressureActive         = 250 * time.Millisecond
	pressureMaxIdle        = 30 * time.Second
)

// Snapshot is one FD headroom sample of an attached executor process.
type Snapshot struct {
	SoftLimit uint32
	OpenCount uint32
}

func (s Snapshot) free() uint32 {
	if s.SoftLimit <= s.OpenCount {
		return 0
	}
	return s.SoftLimit - s.OpenCount
}

type pressureBand uint8

const (
	bandNormal pressureBand = iota
	bandTight
	bandCritical
)

var (
	errLimitsEmpty    = errors.New("proc limits returned empty content")
	maxOpenFilesLabel = []byte("Max open files")
)

// pressureScanner polls an executor's /proc/self/fd and /proc/self/limits
// through read-only FDs handed off at attach time (bound to the executor's
// kernel struct pid). Samples run outside syscallThreadMu.
type pressureScanner struct {
	mu           sync.Mutex
	fdDir        int
	limitsFD     int
	dirBuf       [8192]byte
	limitsBuf    [4096]byte
	band         pressureBand
	interval     time.Duration
	published    Snapshot
	hasPublished bool
	prevSample   Snapshot
	hasPrev      bool
	earliest     time.Time
}

func newPressureScanner(fdDir, limitsFD int) *pressureScanner {
	return &pressureScanner{
		fdDir:    fdDir,
		limitsFD: limitsFD,
		band:     bandNormal,
		interval: pressureActive,
	}
}

func (s *pressureScanner) Close() {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.fdDir >= 0 {
		_ = unix.Close(s.fdDir)
		s.fdDir = -1
	}
	if s.limitsFD >= 0 {
		_ = unix.Close(s.limitsFD)
		s.limitsFD = -1
	}
}

// InitialSample takes the baseline FD snapshot synchronously during attach.
func (s *pressureScanner) InitialSample() (Snapshot, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	started := time.Now()
	snap, err := s.scanLocked()
	if err != nil {
		return Snapshot{}, err
	}
	elapsed := time.Since(started)
	s.band = classifyPressure(bandNormal, snap)
	s.published = snap
	s.hasPublished = true
	s.prevSample = snap
	s.hasPrev = true
	s.interval = nextPressureInterval(s.band, false, pressureActive)
	s.earliest = time.Now().Add(max(pressureMerge, elapsed*32))
	return snap, nil
}

// InitialDelay returns the interval before the first periodic background scan.
func (s *pressureScanner) InitialDelay() time.Duration {
	s.mu.Lock()
	defer s.mu.Unlock()
	return max(s.interval, time.Until(s.earliest))
}

// EventDelay returns how long to wait after an FD table change before scanning,
// coalescing bursts inside pressureMerge while respecting the 32x scan budget.
func (s *pressureScanner) EventDelay(now time.Time) time.Duration {
	s.mu.Lock()
	defer s.mu.Unlock()
	due := now.Add(pressureMerge)
	if s.earliest.After(due) {
		due = s.earliest
	}
	delay := due.Sub(now)
	if delay <= 0 {
		return time.Nanosecond
	}
	return delay
}

// Sample scans the executor's procfs FDs and updates adaptive pacing.
// Process exit / zombie / local close states return notify=false, err=nil so
// AIBinder_linkToDeath remains the sole death authority.
func (s *pressureScanner) Sample(event bool) (Snapshot, bool, time.Duration, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.fdDir < 0 || s.limitsFD < 0 {
		return Snapshot{}, false, pressureMaxIdle, nil
	}
	started := time.Now()
	snap, err := s.scanLocked()
	if err != nil {
		if isProcessUnavailableError(err) {
			return Snapshot{}, false, pressureMaxIdle, nil
		}
		return Snapshot{}, false, pressureMaxIdle, err
	}
	elapsed := time.Since(started)
	band := classifyPressure(s.band, snap)
	notify := !s.hasPublished || significantPressure(s.published, snap, s.band, band)
	activity := event || !s.hasPrev || s.prevSample != snap
	s.interval = nextPressureInterval(band, activity, s.interval)
	s.prevSample = snap
	s.hasPrev = true
	budget := max(pressureMerge, elapsed*32)
	s.earliest = time.Now().Add(budget)
	if notify {
		s.published = snap
		s.hasPublished = true
		s.band = band
	}
	return snap, notify, max(s.interval, budget), nil
}

func isProcessUnavailableError(err error) bool {
	return errors.Is(err, unix.ENOENT) ||
		errors.Is(err, unix.ESRCH) ||
		errors.Is(err, unix.EBADF) ||
		errors.Is(err, errLimitsEmpty)
}

func (s *pressureScanner) scanLocked() (Snapshot, error) {
	if s.fdDir < 0 || s.limitsFD < 0 {
		return Snapshot{}, unix.EBADF
	}
	openCount, err := countOpenFDs(s.fdDir, s.dirBuf[:])
	if err != nil {
		return Snapshot{}, err
	}
	softLimit, err := readNofileSoftLimit(s.limitsFD, s.limitsBuf[:])
	if err != nil {
		return Snapshot{}, err
	}
	return Snapshot{
		SoftLimit: softLimit,
		OpenCount: openCount,
	}, nil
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

func countOpenFDs(dirFD int, buf []byte) (uint32, error) {
	if err := seekStart(dirFD); err != nil {
		return 0, err
	}
	var count uint32
	for {
		n, err := unix.Getdents(dirFD, buf)
		if err == unix.EINTR {
			continue
		}
		if err != nil {
			return 0, err
		}
		if n == 0 {
			return count, nil
		}
		// Linux getdents64 ABI: d_ino(8) + d_off(8) + d_reclen(2) + d_type(1) + d_name[].
		for pos := 0; pos < n; {
			if pos+20 > n {
				return 0, fmt.Errorf("truncated linux_dirent64 entry at offset %d/%d", pos, n)
			}
			reclen := int(binary.LittleEndian.Uint16(buf[pos+16 : pos+18]))
			if reclen < 20 || pos+reclen > n {
				return 0, fmt.Errorf("invalid linux_dirent64 reclen=%d at offset %d/%d", reclen, pos, n)
			}
			nameField := buf[pos+19 : pos+reclen]
			end := bytes.IndexByte(nameField, 0)
			if end < 0 {
				end = len(nameField)
			}
			name := nameField[:end]
			if !isDotEntry(name) {
				count++
			}
			pos += reclen
		}
	}
}

func readNofileSoftLimit(limitsFD int, buf []byte) (uint32, error) {
	// seq_file requires lseek(0, SEEK_SET) before read so seq_lseek resets
	// m->count/m->version and forces proc_pid_limits to sample fresh rlimits.
	if err := seekStart(limitsFD); err != nil {
		return 0, err
	}
	total := 0
	for total < len(buf) {
		n, err := unix.Read(limitsFD, buf[total:])
		if err == unix.EINTR {
			continue
		}
		if err != nil {
			return 0, err
		}
		if n == 0 {
			break
		}
		total += n
	}
	if total == 0 {
		return 0, errLimitsEmpty
	}
	return parseNofileSoftLimit(buf[:total])
}

func parseNofileSoftLimit(data []byte) (uint32, error) {
	for rest := data; len(rest) > 0; {
		line, next, _ := bytes.Cut(rest, []byte{'\n'})
		rest = next
		after, ok := bytes.CutPrefix(line, maxOpenFilesLabel)
		if !ok {
			continue
		}
		fields := bytes.Fields(after)
		if len(fields) < 2 {
			return 0, fmt.Errorf("malformed Max open files line: %q", line)
		}
		soft, err := parseLimitToken(fields[0])
		if err != nil {
			return 0, fmt.Errorf("invalid Max open files soft limit %q: %w", fields[0], err)
		}
		if _, err := parseLimitToken(fields[1]); err != nil {
			return 0, fmt.Errorf("invalid Max open files hard limit %q: %w", fields[1], err)
		}
		return soft, nil
	}
	return 0, errors.New("proc limits missing Max open files entry")
}

func isDotEntry(name []byte) bool {
	return (len(name) == 1 && name[0] == '.') || (len(name) == 2 && name[0] == '.' && name[1] == '.')
}

func parseLimitToken(token []byte) (uint32, error) {
	if bytes.Equal(token, []byte("unlimited")) {
		return math.MaxInt32, nil
	}
	value, err := strconv.ParseUint(string(token), 10, 64)
	if err != nil {
		return 0, err
	}
	if value > math.MaxInt32 {
		return math.MaxInt32, nil
	}
	return uint32(value), nil
}

func classifyPressure(previous pressureBand, current Snapshot) pressureBand {
	free := current.free()
	if free <= pressureReserve || (previous == bandCritical && free < pressureReserve*2) {
		return bandCritical
	}
	tightEnter := max(current.SoftLimit/8, pressureReserve*2)
	tightRecover := max(current.SoftLimit/4, pressureReserve*4)
	if free <= tightEnter || (previous != bandNormal && free < tightRecover) {
		return bandTight
	}
	return bandNormal
}

func significantPressure(previous, current Snapshot, oldBand, band pressureBand) bool {
	oldFree := previous.free()
	free := current.free()
	var diff uint32
	if free >= oldFree {
		diff = free - oldFree
	} else {
		diff = oldFree - free
	}
	return previous.SoftLimit != current.SoftLimit ||
		band != oldBand ||
		(band == bandCritical && free < oldFree) ||
		diff >= max(oldFree/8, pressureReserve/4)
}

func nextPressureInterval(band pressureBand, activity bool, previous time.Duration) time.Duration {
	switch band {
	case bandCritical:
		return pressureMerge
	case bandTight:
		return pressureActive
	default:
		if activity {
			return pressureActive
		}
		return min(previous*2, pressureMaxIdle)
	}
}
