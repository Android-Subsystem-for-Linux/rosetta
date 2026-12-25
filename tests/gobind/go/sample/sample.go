package sample

import (
	"context"
	"errors"
	"fmt"
	"runtime"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/tests/gobind/go/samplebase"
)

// Unannotated symbol with unsupported map type must be ignored by gobind.
type internalState struct {
	extra map[string]any
}

// Unannotated exported function must not be exported to Kotlin.
func InternalHelper(_ internalState) {}

// StreamDescriptors mirrors sentry POD records.
//
//gobind:record
type StreamDescriptors struct {
	MemoryFD  int32
	ControlFD int32
	Capacity  int32
	SlotBytes int32
}

// RichRecord tests nested records, ByteArray equality, UInt/ULong, and emoji UTF-8.
//
//gobind:record
type RichRecord struct {
	Meta    samplebase.MetaRecord
	Payload []byte
	Flags   uint32
	Seq     uint64
}

//gobind:export
type ExecSessionListener interface {
	OnExit(exitCode int64)
	Describe() string
}

//gobind:export
type ExecSession interface {
	Signal(sig int64) error
	WaitExit(ctx context.Context) (int64, error)
}

//gobind:export
type Host interface {
	Exec(ctx context.Context, cmd string, listener ExecSessionListener) (ExecSession, error)
	RoundTripRecord(ctx context.Context, rec RichRecord) (RichRecord, error)
	EchoBox(ctx context.Context, box *Box) (*Box, error)
	SyncEchoBox(box *Box) (*Box, error)
	SyncVoidNotice(msg string)
	SyncReturnString(size int32) string
	SyncReentrantStep(depth int32) (int64, error)
	HoldUntilCancel(ctx context.Context, token string) (int64, error)
	RaceSuccessOnCancel(ctx context.Context) (int64, error)
	ThrowBeforeSuspend(ctx context.Context) (int64, error)
}

//gobind:object
type Box struct {
	sync.Mutex
	value int64
}

var (
	liveBoxes            atomic.Int64
	preCancelEntries     atomic.Int64
	finallyDoneBeforeRet atomic.Bool
)

//gobind:export
func LiveBoxCount() int64 {
	return liveBoxes.Load()
}

//gobind:export
func PreCancelEntryCount() int64 {
	return preCancelEntries.Load()
}

//gobind:export
func FinallyCompletedBeforeGoReturned() bool {
	return finallyDoneBeforeRet.Load()
}

//gobind:export
func NewBox(_ string, value int64) *Box {
	liveBoxes.Add(1)
	b := &Box{value: value}
	runtime.AddCleanup(b, func(_ struct{}) {
		liveBoxes.Add(-1)
	}, struct{}{})
	return b
}

//gobind:export
func ForceGoGC() {
	runtime.GC()
	runtime.GC()
}

//gobind:export
func NewNilBox() (*Box, error) {
	return nil, nil
}

//gobind:export
func ResetCounters() {
	liveBoxes.Store(0)
	preCancelEntries.Store(0)
	finallyDoneBeforeRet.Store(false)
}

func (*Box) CPUFeatures() string {
	return "gobind-v2-jna"
}

func (b *Box) SyscallCompatibility(os, archName string) string {
	return os + "/" + archName
}

func (b *Box) Value() int64 {
	b.Lock()
	defer b.Unlock()
	return b.value
}

func (b *Box) AddAsync(ctx context.Context, delta int64) (int64, error) {
	if err := ctx.Err(); err != nil {
		return 0, err
	}
	b.Lock()
	b.value += delta
	v := b.value
	b.Unlock()
	return v, nil
}

//gobind:export
func PrimitivesEcho(b bool, i32 int32, i64 int64, u32 uint32, u64 uint64, f32 float32, f64 float64, s string) (string, error) {
	return fmt.Sprintf("%t|%d|%d|%d|%d|%.2f|%.3f|%s", b, i32, i64, u32, u64, f32, f64, s), nil
}

//gobind:export
func EchoBytes(data []byte) []byte {
	if len(data) == 0 {
		return nil
	}
	out := make([]byte, len(data))
	for i, v := range data {
		out[i] = v ^ 0x5A
	}
	return out
}

//gobind:export
func EchoBytesAsync(ctx context.Context, data []byte) ([]byte, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	return EchoBytes(data), nil
}

//gobind:export
//gobind:direct buf
func TransformDirect(buf []byte, xorKey uint32, tag string) (int32, error) {
	if tag == "fail" {
		return 0, errors.New("direct failed 🚀")
	}
	for i := range buf {
		buf[i] ^= byte(xorKey)
	}
	return int32(len(buf)), nil
}

//gobind:export
func RoundTripRecord(rec RichRecord) RichRecord {
	out := rec
	out.Flags++
	out.Seq += 10
	out.Meta.Version++
	return out
}

//gobind:export
func RoundTripRecordAsync(ctx context.Context, rec RichRecord) (RichRecord, error) {
	if err := ctx.Err(); err != nil {
		return RichRecord{}, err
	}
	return RoundTripRecord(rec), nil
}

//gobind:export
func MakeStreamDescriptors(memFD, ctrlFD, capacity, slotBytes int32) StreamDescriptors {
	return StreamDescriptors{
		MemoryFD:  memFD,
		ControlFD: ctrlFD,
		Capacity:  capacity,
		SlotBytes: slotBytes,
	}
}

//gobind:export
func SyncPanic() int32 {
	panic("sync boom 💥")
}

//gobind:export
func AsyncPanic(ctx context.Context) (int32, error) {
	_ = ctx
	panic("async boom 💥")
}

//gobind:export
func AsyncInternalTimeout(ctx context.Context) error {
	_ = ctx
	return context.DeadlineExceeded
}

//gobind:export
func AsyncFailUTF8(ctx context.Context) error {
	_ = ctx
	return errors.New("broken pipe 🚀\x00tail")
}

//gobind:export
func SyncFailUTF8() error {
	return errors.New("sync pipe 🚀\x00tail")
}

//gobind:export
func SyncStringOfSize(size int32) string {
	return strings.Repeat("a", int(size))
}

//gobind:export
func DriveSyncCallbackString(host Host, size int32) string {
	return host.SyncReturnString(size)
}

//gobind:export
func DriveSyncReentrant(host Host, depth int32) (int64, error) {
	if depth <= 0 {
		return 1, nil
	}
	v, err := host.SyncReentrantStep(depth - 1)
	if err != nil {
		return 0, err
	}
	return v + int64(depth), nil
}

//gobind:export
func DriveSyncVoidNotice(host Host, msg string) {
	host.SyncVoidNotice(msg)
}

//gobind:export
func DriveTwoIfacesAndBox(host Host, listener ExecSessionListener, box *Box) int64 {
	_ = host
	_ = listener
	return box.Value()
}

//gobind:export
func AwaitCancelFromKotlin(ctx context.Context) (int64, error) {
	preCancelEntries.Add(1)
	<-ctx.Done()
	return 0, ctx.Err()
}

type goListener struct {
	mu       sync.Mutex
	exitCode int64
	called   bool
}

func (l *goListener) OnExit(exitCode int64) {
	l.mu.Lock()
	l.exitCode = exitCode
	l.called = true
	l.mu.Unlock()
}

func (l *goListener) Describe() string {
	return "go-listener-🚀"
}

//gobind:export
func DriveHostExec(ctx context.Context, host Host, cmd string) (int64, error) {
	listener := &goListener{}
	sess, err := host.Exec(ctx, cmd, listener)
	if err != nil {
		return 0, err
	}
	if err := sess.Signal(15); err != nil {
		return 0, err
	}
	code, err := sess.WaitExit(ctx)
	if err != nil {
		return 0, err
	}
	listener.mu.Lock()
	listenerCode := listener.exitCode
	listenerCalled := listener.called
	listener.mu.Unlock()
	if !listenerCalled {
		return 0, errors.New("listener OnExit was not invoked")
	}
	return code*100 + listenerCode, nil
}

//gobind:export
func DriveHostRecordAndBox(ctx context.Context, host Host, rec RichRecord, box *Box) (RichRecord, error) {
	gotRec, err := host.RoundTripRecord(ctx, rec)
	if err != nil {
		return RichRecord{}, err
	}
	gotBox, err := host.EchoBox(ctx, box)
	if err != nil {
		return RichRecord{}, err
	}
	syncBox, err := host.SyncEchoBox(gotBox)
	if err != nil {
		return RichRecord{}, err
	}
	gotRec.Seq += uint64(syncBox.Value())
	host.SyncVoidNotice("ok-notice")
	return gotRec, nil
}

//gobind:export
func DriveCancelWaitsForFinally(ctx context.Context, host Host, cancelAfterMs int64) error {
	subCtx, cancel := context.WithTimeout(ctx, time.Duration(cancelAfterMs)*time.Millisecond)
	defer cancel()
	_, err := host.HoldUntilCancel(subCtx, "fd-token")
	return err
}

//gobind:export
func DrivePreCanceledHold(host Host) error {
	subCtx, cancel := context.WithCancel(context.Background())
	cancel()
	_, err := host.HoldUntilCancel(subCtx, "fd-token")
	return err
}

//gobind:export
func DriveSyncEchoBoxFailureReleasesHandle(host Host) error {
	b := NewBox("ephemeral", 123)
	_, err := host.SyncEchoBox(b)
	return err
}

//gobind:export
func MarkFinallyDone() {
	finallyDoneBeforeRet.Store(true)
}

//gobind:export
func DriveCancelRacePreservesSuccess(ctx context.Context, host Host) (int64, error) {
	subCtx, cancel := context.WithTimeout(ctx, 25*time.Millisecond)
	defer cancel()
	return host.RaceSuccessOnCancel(subCtx)
}

//gobind:export
func DriveThrowBeforeSuspend(ctx context.Context, host Host) (int64, error) {
	return host.ThrowBeforeSuspend(ctx)
}

//gobind:export
func DriveConcurrentCallbacks(ctx context.Context, host samplebase.CombinedHost, workers, iters int32) (int64, error) {
	var wg sync.WaitGroup
	var errMu sync.Mutex
	var firstErr error
	var total atomic.Int64

	for w := range int(workers) {
		wg.Add(1)
		go func(worker int) {
			defer wg.Done()
			for i := range int(iters) {
				key := fmt.Sprintf("w%d-i%d", worker, i)
				host.WriteTag(key)
				val, err := host.ReadLabel(ctx, key)
				if err != nil {
					errMu.Lock()
					if firstErr == nil {
						firstErr = err
					}
					errMu.Unlock()
					return
				}
				if val != "label:"+key {
					errMu.Lock()
					if firstErr == nil {
						firstErr = fmt.Errorf("unexpected label %q for %q", val, key)
					}
					errMu.Unlock()
					return
				}
				total.Add(1)
			}
		}(w)
	}
	wg.Wait()
	if firstErr != nil {
		return 0, firstErr
	}
	return total.Load(), nil
}

// SliceTreeRecord tests nested slices of records, primitive slices, and [][]byte.
//
//gobind:record
type SliceTreeRecord struct {
	Label   string
	Numbers []uint32
	Blobs   [][]byte
	Items   []RichRecord
}

// SliceHost exercises sync and async Kotlin callbacks with slice parameters and return values.
//
//gobind:export
type SliceHost interface {
	SyncEchoSlices(items []SliceTreeRecord) []SliceTreeRecord
	AsyncEchoSlices(ctx context.Context, items []SliceTreeRecord) ([]SliceTreeRecord, error)
}

//gobind:export
func RoundTripSliceTree(in []SliceTreeRecord) []SliceTreeRecord {
	return in
}

//gobind:export
func RoundTripSliceTreeAsync(ctx context.Context, in []SliceTreeRecord) ([]SliceTreeRecord, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	return in, nil
}

//gobind:export
func DriveSyncSliceCallback(host SliceHost, in []SliceTreeRecord) []SliceTreeRecord {
	return host.SyncEchoSlices(in)
}

//gobind:export
func DriveAsyncSliceCallback(ctx context.Context, host SliceHost, in []SliceTreeRecord) ([]SliceTreeRecord, error) {
	return host.AsyncEchoSlices(ctx, in)
}
