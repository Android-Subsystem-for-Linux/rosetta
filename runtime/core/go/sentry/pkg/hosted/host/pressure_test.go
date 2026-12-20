//go:build android && arm64

package host

import (
	"math"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

func TestParseNofileSoftLimit(t *testing.T) {
	sample := []byte(
		"Limit                     Soft Limit           Hard Limit           Units     \n" +
			"Max cpu time              unlimited            unlimited            seconds   \n" +
			"Max open files            32768                32768                files     \n",
	)
	got, err := parseNofileSoftLimit(sample)
	if err != nil || got != 32768 {
		t.Fatalf("parseNofileSoftLimit numeric = (%d, %v), want (32768, nil)", got, err)
	}

	unlimited := []byte("Max open files            unlimited            unlimited            files     \n")
	got, err = parseNofileSoftLimit(unlimited)
	if err != nil || got != math.MaxInt32 {
		t.Fatalf("parseNofileSoftLimit unlimited = (%d, %v), want (%d, nil)", got, err, math.MaxInt32)
	}

	huge := []byte("Max open files            999999999999         999999999999         files     \n")
	got, err = parseNofileSoftLimit(huge)
	if err != nil || got != math.MaxInt32 {
		t.Fatalf("parseNofileSoftLimit clamp = (%d, %v), want (%d, nil)", got, err, math.MaxInt32)
	}

	for _, bad := range [][]byte{
		[]byte("Max cpu time unlimited unlimited seconds\n"),
		[]byte("Max open files 1024\n"),
		[]byte("Max open files abc 1024 files\n"),
		[]byte("Max open files 1024 xyz files\n"),
	} {
		if _, err := parseNofileSoftLimit(bad); err == nil {
			t.Errorf("parseNofileSoftLimit(%q) succeeded unexpectedly", bad)
		}
	}
}

func TestPressurePolicyBandsSignificanceAndBackoff(t *testing.T) {
	if got := classifyPressure(bandNormal, Snapshot{SoftLimit: 1024, OpenCount: 512}); got != bandNormal {
		t.Fatalf("healthy band = %v, want normal", got)
	}
	if got := classifyPressure(bandNormal, Snapshot{SoftLimit: 1024, OpenCount: 896}); got != bandTight {
		t.Fatalf("tight entry = %v, want tight", got)
	}
	if got := classifyPressure(bandTight, Snapshot{SoftLimit: 1024, OpenCount: 780}); got != bandTight {
		t.Fatalf("tight hysteresis = %v, want tight", got)
	}
	if got := classifyPressure(bandTight, Snapshot{SoftLimit: 1024, OpenCount: 768}); got != bandNormal {
		t.Fatalf("tight recovery = %v, want normal", got)
	}
	if got := classifyPressure(bandNormal, Snapshot{SoftLimit: 1024, OpenCount: 960}); got != bandCritical {
		t.Fatalf("critical entry = %v, want critical", got)
	}
	if got := classifyPressure(bandCritical, Snapshot{SoftLimit: 1024, OpenCount: 900}); got != bandCritical {
		t.Fatalf("critical hysteresis = %v, want critical", got)
	}
	if got := classifyPressure(bandCritical, Snapshot{SoftLimit: 1024, OpenCount: 896}); got != bandTight {
		t.Fatalf("critical recovery = %v, want tight", got)
	}

	base := Snapshot{SoftLimit: 1024, OpenCount: 512}
	if significantPressure(base, Snapshot{SoftLimit: 1024, OpenCount: 520}, bandNormal, bandNormal) {
		t.Fatal("small change inside normal band should not notify")
	}
	if !significantPressure(base, Snapshot{SoftLimit: 1024, OpenCount: 576}, bandNormal, bandNormal) {
		t.Fatal("1/8 free delta should notify")
	}
	if !significantPressure(base, Snapshot{SoftLimit: 2048, OpenCount: 512}, bandNormal, bandNormal) {
		t.Fatal("soft limit change should notify")
	}
	if !significantPressure(
		Snapshot{SoftLimit: 1024, OpenCount: 970},
		Snapshot{SoftLimit: 1024, OpenCount: 971},
		bandCritical, bandCritical,
	) {
		t.Fatal("tightening inside critical band should always notify")
	}

	interval := pressureActive
	for _, want := range []time.Duration{
		500 * time.Millisecond,
		1 * time.Second,
		2 * time.Second,
		4 * time.Second,
		8 * time.Second,
		16 * time.Second,
		30 * time.Second,
		30 * time.Second,
	} {
		interval = nextPressureInterval(bandNormal, false, interval)
		if interval != want {
			t.Fatalf("backoff = %v, want %v", interval, want)
		}
	}
	if got := nextPressureInterval(bandNormal, true, interval); got != pressureActive {
		t.Fatalf("activity reset = %v, want %v", got, pressureActive)
	}
	if got := nextPressureInterval(bandCritical, false, interval); got != pressureMerge {
		t.Fatalf("critical interval = %v, want %v", got, pressureMerge)
	}
}

func openSelfProcfs(t *testing.T) (int, int) {
	t.Helper()
	fdDir, err := unix.Open("/proc/self/fd", unix.O_RDONLY|unix.O_DIRECTORY|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatalf("open /proc/self/fd: %v", err)
	}
	limitsFD, err := unix.Open("/proc/self/limits", unix.O_RDONLY|unix.O_CLOEXEC, 0)
	if err != nil {
		_ = unix.Close(fdDir)
		t.Fatalf("open /proc/self/limits: %v", err)
	}
	return fdDir, limitsFD
}

func TestPressureScannerTracksLiveFDsAndHandlesClosedState(t *testing.T) {
	fdDir, limitsFD := openSelfProcfs(t)
	scanner := newPressureScanner(fdDir, limitsFD)
	defer scanner.Close()

	initial, err := scanner.InitialSample()
	if err != nil {
		t.Fatalf("InitialSample: %v", err)
	}
	var rl unix.Rlimit
	if err := unix.Getrlimit(unix.RLIMIT_NOFILE, &rl); err != nil {
		t.Fatalf("Getrlimit: %v", err)
	}
	wantSoft := uint32(min(rl.Cur, uint64(math.MaxInt32)))
	if initial.SoftLimit != wantSoft {
		t.Fatalf("SoftLimit = %d, want %d", initial.SoftLimit, wantSoft)
	}
	if initial.OpenCount == 0 {
		t.Fatal("OpenCount = 0 for live process")
	}

	const extraCount = 12
	extras := make([]int, 0, extraCount)
	defer func() {
		for _, fd := range extras {
			_ = unix.Close(fd)
		}
	}()
	for range extraCount {
		fd, err := unix.Open("/dev/null", unix.O_RDONLY|unix.O_CLOEXEC, 0)
		if err != nil {
			t.Fatalf("open /dev/null: %v", err)
		}
		extras = append(extras, fd)
	}

	afterOpen, _, _, err := scanner.Sample(true)
	if err != nil {
		t.Fatalf("Sample after open: %v", err)
	}
	if afterOpen.OpenCount < initial.OpenCount+extraCount {
		t.Fatalf("OpenCount after opening %d FDs = %d, initial = %d",
			extraCount, afterOpen.OpenCount, initial.OpenCount)
	}

	for _, fd := range extras {
		_ = unix.Close(fd)
	}
	extras = nil

	afterClose, _, _, err := scanner.Sample(true)
	if err != nil {
		t.Fatalf("Sample after close: %v", err)
	}
	if afterClose.OpenCount > afterOpen.OpenCount-extraCount {
		t.Fatalf("OpenCount after closing %d FDs = %d, peak = %d",
			extraCount, afterClose.OpenCount, afterOpen.OpenCount)
	}

	// Closing the scanner must make subsequent Sample calls return cleanly with err=nil.
	scanner.Close()
	if _, notify, nextDelay, err := scanner.Sample(false); err != nil || notify || nextDelay != pressureMaxIdle {
		t.Fatalf("closed Sample = (notify=%t, delay=%v, err=%v), want (false, %v, nil)",
			notify, nextDelay, err, pressureMaxIdle)
	}
}

func TestIsProcessUnavailableError(t *testing.T) {
	for _, err := range []error{unix.ENOENT, unix.ESRCH, unix.EBADF, errLimitsEmpty} {
		if !isProcessUnavailableError(err) {
			t.Errorf("isProcessUnavailableError(%v) = false, want true", err)
		}
	}
	if isProcessUnavailableError(unix.EIO) {
		t.Error("isProcessUnavailableError(EIO) = true, want false")
	}
}
