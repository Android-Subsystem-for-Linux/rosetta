//go:build linux || android

// Package bytestream publishes bounded output to one Android consumer.
package bytestream

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"os"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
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
	ctx      context.Context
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
	memory, err := memutil.CreateMemFD("asl-byte-stream", unix.MFD_CLOEXEC)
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
	sockets, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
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
	ctx, cancel := context.WithCancel(owner)
	w.ctx = ctx
	stop := context.AfterFunc(ctx, func() { _ = w.control.Close() })
	recvDone := make(chan struct{})
	defer func() {
		cancel()
		stop()
		_ = w.control.Close()
		<-recvDone
	}()
	go func() {
		defer close(recvDone)
		w.receiveConsumed(cancel)
	}()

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
	var buf [64]byte
	for {
		n, err := w.control.Read(buf[:])
		if err != nil {
			return
		}
		var frame hostedpb.StreamControl
		if err := proto.Unmarshal(buf[:n], &frame); err != nil || !frame.GetConsumed() {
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
	case <-w.ctx.Done():
		return w.ctx.Err()
	case <-w.consumed:
		w.pending--
		return nil
	}
}

func (w *Writer) send(frame *hostedpb.StreamControl) error {
	encoded, err := proto.Marshal(frame)
	if err != nil {
		return err
	}
	_, err = w.control.Write(encoded)
	return err
}

func (w *Writer) nextSlot(ctx context.Context) ([]byte, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if err := w.ctx.Err(); err != nil {
		return nil, err
	}
	if w.pending == slotCount {
		if err := w.waitConsumed(ctx); err != nil {
			return nil, err
		}
	}
	return w.data[w.next : w.next+SlotBytes], nil
}

func (w *Writer) publish(n int) error {
	if err := w.send(&hostedpb.StreamControl{
		Kind: &hostedpb.StreamControl_ReadyBytes{ReadyBytes: uint32(n)},
	}); err != nil {
		return err
	}
	w.next = (w.next + SlotBytes) % Capacity
	w.pending++
	return nil
}

// Write publishes bytes from producers that accept an io.Writer.
func (w *Writer) Write(data []byte) (int, error) {
	written := 0
	for written < len(data) {
		slot, err := w.nextSlot(w.ctx)
		if err != nil {
			return written, err
		}
		n := copy(slot, data[written:])
		if err := w.publish(n); err != nil {
			return written, err
		}
		written += n
	}
	return written, nil
}

// CopyFrom fills the shared slots directly. VFS reads use requestCtx, which
// can end before the stream so a canceled source still reports its error.
func (w *Writer) CopyFrom(requestCtx context.Context, source io.Reader) error {
	for {
		slot, err := w.nextSlot(requestCtx)
		if err != nil {
			return err
		}
		n, readErr := source.Read(slot)
		if n > 0 {
			if err := w.publish(n); err != nil {
				return err
			}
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
}
