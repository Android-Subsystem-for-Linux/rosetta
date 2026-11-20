//go:build linux || android

// Package bytestream publishes bounded output to one Android consumer.
package bytestream

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"os"

	hostedpb "github.com/LukeXeon/rosetta/core/api/rosetta/hosted"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/encoding/protodelim"
	"gvisor.dev/gvisor/pkg/cleanup"
	"gvisor.dev/gvisor/pkg/memutil"
)

const (
	SlotBytes = 16 * 1024
	Capacity  = 8 * SlotBytes
	slotCount = Capacity / SlotBytes
)

// Reader holds two FDs transferred to the receiving process.
type Reader struct {
	MemoryFD, ControlFD int
}

// Writer owns the mapping and the producer side of the control socket.
type Writer struct {
	data     []byte
	control  net.Conn
	consumed chan struct{}
	next     int
	pending  int
}

// Start transfers the reader's descriptors and runs produce for this stream.
// The owner context and a closed client socket both cancel produce.
func Start(owner context.Context, produce func(context.Context, *Writer) error) (Reader, error) {
	if err := owner.Err(); err != nil {
		return Reader{}, err
	}
	memory, err := memutil.CreateMemFD("rosetta-byte-stream", unix.MFD_CLOEXEC)
	if err != nil {
		return Reader{}, fmt.Errorf("byte stream memfd: %w", err)
	}
	cu := cleanup.Make(func() { _ = unix.Close(memory) })
	defer cu.Clean()
	if err := unix.Ftruncate(memory, Capacity); err != nil {
		return Reader{}, fmt.Errorf("byte stream size %d: %w", Capacity, err)
	}
	data, err := unix.Mmap(memory, 0, Capacity, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		return Reader{}, fmt.Errorf("byte stream mmap: %w", err)
	}
	cu.Add(func() { _ = unix.Munmap(data) })
	sockets, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return Reader{}, fmt.Errorf("byte stream control socket: %w", err)
	}
	cu.Add(func() { _ = unix.Close(sockets[1]) })
	producer := os.NewFile(uintptr(sockets[0]), "byte-stream-control")
	control, err := net.FileConn(producer)
	_ = producer.Close()
	if err != nil {
		return Reader{}, fmt.Errorf("byte stream control connection: %w", err)
	}
	w := &Writer{data: data, control: control, consumed: make(chan struct{}, slotCount)}
	cu.Release()
	go w.run(owner, produce)
	return Reader{MemoryFD: memory, ControlFD: sockets[1]}, nil
}

func (w *Writer) run(owner context.Context, produce func(context.Context, *Writer) error) {
	defer func() { _ = unix.Munmap(w.data) }()
	defer func() { _ = w.control.Close() }()
	ctx, cancel := context.WithCancel(owner)
	defer cancel()
	stop := context.AfterFunc(ctx, func() { _ = w.control.Close() })
	defer stop()
	go w.receiveConsumed(cancel)

	var failure string
	if err := produce(ctx, w); err != nil {
		failure = err.Error()
	}
	if ctx.Err() != nil {
		return
	}
	if err := w.send(&hostedpb.StreamControl{Kind: &hostedpb.StreamControl_Finished{Finished: failure}}); err != nil {
		return
	}
	// The reader can acknowledge its remaining slots before seeing Finished.
	for w.pending > 0 {
		if err := w.waitConsumed(ctx); err != nil {
			return
		}
	}
}

func (w *Writer) receiveConsumed(cancel context.CancelFunc) {
	defer cancel()
	control := bufio.NewReader(w.control)
	options := protodelim.UnmarshalOptions{MaxSize: 64}
	for {
		var frame hostedpb.StreamControl
		if err := options.UnmarshalFrom(control, &frame); err != nil || !frame.GetConsumed() {
			return
		}
		select {
		case w.consumed <- struct{}{}:
		default:
			return
		}
	}
}

func (w *Writer) waitConsumed(ctx context.Context) error {
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-w.consumed:
		w.pending--
		return nil
	}
}

func (w *Writer) send(frame *hostedpb.StreamControl) error {
	_, err := protodelim.MarshalTo(w.control, frame)
	return err
}

// CopyFrom fills the shared slots directly. VFS reads use requestCtx, which
// can end before the stream so a canceled source still reports its error.
func (w *Writer) CopyFrom(requestCtx context.Context, source io.Reader) error {
	for requestCtx.Err() == nil {
		if w.pending == slotCount {
			if err := w.waitConsumed(requestCtx); err != nil {
				return err
			}
		}
		slot := w.data[w.next : w.next+SlotBytes]
		n, readErr := source.Read(slot)
		if n > 0 {
			err := w.send(&hostedpb.StreamControl{
				Kind: &hostedpb.StreamControl_ReadyBytes{ReadyBytes: uint32(n)},
			})
			if err != nil {
				return err
			}
			w.next = (w.next + SlotBytes) % Capacity
			w.pending++
		}
		if errors.Is(readErr, io.EOF) {
			return nil
		}
		if readErr != nil {
			return readErr
		}
		if n == 0 {
			return io.ErrNoProgress
		}
	}
	return requestCtx.Err()
}
