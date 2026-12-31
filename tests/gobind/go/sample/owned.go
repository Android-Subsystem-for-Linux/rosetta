package sample

import (
	"context"
	"runtime"
	"sync"
	"sync/atomic"
	"time"
)

var (
	liveOwnedPayloads atomic.Int64
	ownedRaceStarted  atomic.Int64

	ownedHoldMu      sync.Mutex
	ownedHoldCh      chan struct{}
	ownedHoldEntered atomic.Bool
)

// BytesHost exercises sync and async Kotlin callbacks returning []byte.
//
//gobind:export
type BytesHost interface {
	SyncEchoBytes(data []byte) []byte
	AsyncEchoBytes(ctx context.Context, data []byte) ([]byte, error)
}

//gobind:export
func DriveSyncBytesCallback(host BytesHost, data []byte) []byte {
	return host.SyncEchoBytes(data)
}

//gobind:export
func DriveAsyncBytesCallback(ctx context.Context, host BytesHost, data []byte) ([]byte, error) {
	return host.AsyncEchoBytes(ctx, data)
}

//gobind:export
func LiveOwnedPayloadCount() int64 {
	return liveOwnedPayloads.Load()
}

//gobind:export
func OwnedRaceStartedCount() int64 {
	return ownedRaceStarted.Load()
}

//gobind:export
func ResetOwnedCounters() {
	ownedRaceStarted.Store(0)
	PrepareOwnedHold()
}

//gobind:export
func PrepareOwnedHold() {
	ownedHoldMu.Lock()
	ownedHoldCh = make(chan struct{})
	ownedHoldEntered.Store(false)
	ownedHoldMu.Unlock()
}

//gobind:export
func OwnedHoldEntered() bool {
	return ownedHoldEntered.Load()
}

//gobind:export
func ReleaseOwnedHold() {
	ownedHoldMu.Lock()
	ch := ownedHoldCh
	ownedHoldCh = nil
	ownedHoldMu.Unlock()
	if ch != nil {
		close(ch)
	}
}

func makeTrackedOwned(size int32, seed int32) []byte {
	if size <= 0 {
		return nil
	}
	buf := make([]byte, size)
	for i := range buf {
		buf[i] = byte((i + int(seed)) & 0xFF)
	}
	liveOwnedPayloads.Add(1)
	runtime.AddCleanup(&buf[0], func(_ struct{}) {
		liveOwnedPayloads.Add(-1)
	}, struct{}{})
	return buf
}

func checksumBytes(data []byte) uint64 {
	var sum uint64 = 14695981039346656037
	for _, b := range data {
		sum ^= uint64(b)
		sum *= 1099511628211
	}
	return sum
}

//gobind:export
//gobind:owned return
func MakeOwnedBytes(size int32, seed int32) []byte {
	return makeTrackedOwned(size, seed)
}

//gobind:export
//gobind:owned return
func MakeOwnedBytesAsync(ctx context.Context, size int32, seed int32) ([]byte, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	return makeTrackedOwned(size, seed), nil
}

//gobind:export
//gobind:owned return
func MakeOwnedBytesOnCancelRace(ctx context.Context, size int32) ([]byte, error) {
	ownedRaceStarted.Add(1)
	<-ctx.Done()
	// Give Kotlin cancellation a moment to settle so EV_GO_DONE hits the cancel-race path.
	time.Sleep(20 * time.Millisecond)
	return makeTrackedOwned(size, 0x33), nil
}

//gobind:export
//gobind:owned data
func ChecksumOwned(data []byte) uint64 {
	return checksumBytes(data)
}

//gobind:export
//gobind:owned a
//gobind:owned b
func ChecksumOwnedTwo(a []byte, b []byte) uint64 {
	return checksumBytes(a) ^ (checksumBytes(b) << 1)
}

//gobind:export
//gobind:owned a
//gobind:owned b
func ChecksumOwnedTwoAsync(ctx context.Context, a []byte, b []byte) (uint64, error) {
	if err := ctx.Err(); err != nil {
		return 0, err
	}
	return ChecksumOwnedTwo(a, b), nil
}

//gobind:export
//gobind:owned data
func HoldOwnedAndChecksumAsync(ctx context.Context, data []byte) (uint64, error) {
	ownedHoldMu.Lock()
	ch := ownedHoldCh
	ownedHoldMu.Unlock()
	ownedHoldEntered.Store(true)
	if ch != nil {
		select {
		case <-ch:
		case <-ctx.Done():
			return 0, ctx.Err()
		}
	}
	return checksumBytes(data), nil
}

//gobind:export
//gobind:owned in
//gobind:owned return
func AliasOwnedSync(in []byte, offset int32) []byte {
	if int(offset) < 0 || int(offset) > len(in) {
		return nil
	}
	return in[offset:]
}

//gobind:export
//gobind:owned in
//gobind:owned return
func AliasOwnedAsync(ctx context.Context, in []byte, offset int32) ([]byte, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	return AliasOwnedSync(in, offset), nil
}

//gobind:owned data
func (b *Box) AddOwnedLengthAsync(ctx context.Context, data []byte) (int64, error) {
	if err := ctx.Err(); err != nil {
		return 0, err
	}
	b.Lock()
	b.value += int64(len(data))
	v := b.value
	b.Unlock()
	return v, nil
}

//gobind:owned return
func (b *Box) OwnedSnapshot(size int32) []byte {
	b.Lock()
	seed := int32(b.value)
	b.Unlock()
	return makeTrackedOwned(size, seed)
}
