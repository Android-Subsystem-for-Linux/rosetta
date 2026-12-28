//go:build linux || android

package v4l2

import (
	"sync"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

// mmapObject exposes a hostdev.FDBacking as a gVisor memmap.Mappable + MappingIdentity.
//
// +stateify savable
type mmapObject struct {
	hostdev.MappableBase

	refs    atomic.Int32 `state:"nosave"`
	inodeID uint64
	size    uint64
}

var (
	_ memmap.Mappable        = (*mmapObject)(nil)
	_ memmap.MappingIdentity = (*mmapObject)(nil)
)

func newMmapObject(inodeID, size uint64, backing *hostdev.FDBacking) (*mmapObject, error) {
	aligned, ok := hostdev.HostPageRoundUp(size)
	if !ok {
		return nil, linuxerr.EINVAL
	}
	obj := &mmapObject{
		MappableBase: hostdev.MappableBase{
			Aligned: aligned,
			Backing: backing,
		},
		inodeID: inodeID,
		size:    size,
	}
	obj.refs.Store(1)
	return obj, nil
}

func allocMemfdMmapObject(name string, inodeID, size uint64) (*mmapObject, error) {
	aligned, ok := hostdev.HostPageRoundUp(size)
	if !ok {
		return nil, linuxerr.EINVAL
	}
	backing, err := hostdev.CreateMemfdBacking(name, aligned)
	if err != nil {
		return nil, err
	}
	obj, err := newMmapObject(inodeID, aligned, backing)
	if err != nil {
		_ = backing.Close()
		return nil, err
	}
	return obj, nil
}

func (o *mmapObject) IncRef() { o.refs.Add(1) }

func (o *mmapObject) DecRef(context.Context) {
	if o.refs.Add(-1) == 0 && o.Backing != nil {
		o.Backing.MappableRelease()
	}
}

func (*mmapObject) MappedName(context.Context) string { return "v4l2-buffer" }
func (o *mmapObject) InodeID() uint64                 { return o.inodeID }

func configureSlotMMap(opts *memmap.MMapOpts, obj *mmapObject, relOffset uint64) error {
	if obj == nil {
		return linuxerr.EINVAL
	}
	if opts.Length == 0 || relOffset >= obj.Aligned || opts.Length > obj.Aligned-relOffset {
		return linuxerr.EINVAL
	}
	obj.IncRef()
	opts.Offset = relOffset
	opts.MaxPerms = opts.MaxPerms.Intersect(hostarch.ReadWrite)
	opts.Mappable = obj
	opts.MappingIdentity = obj
	return nil
}

type queuedV4L2Event struct {
	evType   uint32
	changes  uint32
	sequence uint32
	ts       time.Time
}

type v4l2EventQueue struct {
	subSourceChange bool
	subEOS          bool
	seq             uint32
	events          []queuedV4L2Event
}

func (q *v4l2EventQueue) subscribe(evType uint32, sub, allowSourceChange bool) error {
	switch evType {
	case v4l2EventSourceChange:
		if !allowSourceChange {
			return linuxerr.EINVAL
		}
		q.subSourceChange = sub
	case v4l2EventEOS:
		q.subEOS = sub
	case v4l2EventAll:
		if sub {
			return linuxerr.EINVAL
		}
		q.subSourceChange = false
		q.subEOS = false
		q.events = nil
	default:
		return linuxerr.EINVAL
	}
	return nil
}

func (q *v4l2EventQueue) push(evType, changes uint32) bool {
	if evType == v4l2EventSourceChange && !q.subSourceChange {
		return false
	}
	if evType == v4l2EventEOS && !q.subEOS {
		return false
	}
	q.events = append(q.events, queuedV4L2Event{
		evType:   evType,
		changes:  changes,
		sequence: q.seq,
		ts:       time.Now(),
	})
	q.seq++
	return true
}

func (q *v4l2EventQueue) dqEvent(ctx context.Context, io usermem.IO, addr hostarch.Addr, mu *sync.Mutex) error {
	mu.Lock()
	if len(q.events) == 0 {
		mu.Unlock()
		return linuxerr.ENOENT
	}
	ev := q.events[0]
	q.events = q.events[1:]
	pending := uint32(len(q.events))
	mu.Unlock()

	var buf [sizeEvent]byte
	hostdev.Put32(buf[:], 0, ev.evType)
	if ev.evType == v4l2EventSourceChange {
		hostdev.Put32(buf[:], offEventU, ev.changes)
	}
	hostdev.Put32(buf[:], offEventPending, pending)
	hostdev.Put32(buf[:], offEventSequence, ev.sequence)
	hostdev.PutI64(buf[:], offEventTime, ev.ts.Unix())
	hostdev.PutI64(buf[:], offEventTime+8, int64(ev.ts.Nanosecond()))
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func waitForQueueReady(
	t *kernel.Task,
	mu *sync.Mutex,
	wq *waiter.Queue,
	nonBlocking bool,
	readyFn func() bool,
) error {
	for {
		if readyFn() {
			return nil
		}
		if nonBlocking {
			return linuxerr.EAGAIN
		}
		e, ch := waiter.NewChannelEntry(waiter.ReadableEvents | waiter.WritableEvents | waiter.EventErr)
		wq.EventRegister(&e)
		if readyFn() {
			wq.EventUnregister(&e)
			return nil
		}
		mu.Unlock()
		err := t.Block(ch)
		mu.Lock()
		wq.EventUnregister(&e)
		if err != nil {
			return linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
		}
	}
}
