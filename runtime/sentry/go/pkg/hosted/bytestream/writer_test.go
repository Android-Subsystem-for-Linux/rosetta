//go:build linux || android

package bytestream

import (
	"bytes"
	"context"
	"errors"
	"io"
	"os"
	"testing"
	"testing/iotest"
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"google.golang.org/protobuf/proto"
)

func recvFrame(t *testing.T, control *os.File) hostedpb.StreamControl {
	t.Helper()
	var buf [4096]byte
	n, err := control.Read(buf[:])
	if err != nil {
		t.Fatal(err)
	}
	var frame hostedpb.StreamControl
	if err := proto.Unmarshal(buf[:n], &frame); err != nil {
		t.Fatal(err)
	}
	return frame
}

func sendAck(t *testing.T, control *os.File) {
	t.Helper()
	ack, err := proto.Marshal(&hostedpb.StreamControl{
		Kind: &hostedpb.StreamControl_Consumed{Consumed: true},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := control.Write(ack); err != nil {
		t.Fatal(err)
	}
}

func TestSharedByteStreamWrapAndTerminal(t *testing.T) {
	owner, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	payload := make([]byte, 2*Capacity+17)
	for i := range payload {
		payload[i] = byte(i/SlotBytes) ^ byte(i)
	}
	failure := errors.New("source failed")
	descriptors, err := Start(owner, func(ctx context.Context, writer *Writer) error {
		source := io.MultiReader(bytes.NewReader(payload), iotest.ErrReader(failure))
		return writer.CopyFrom(ctx, source)
	})
	if err != nil {
		t.Fatal(err)
	}
	data := os.NewFile(uintptr(descriptors.MemoryFD), "stream-test-data")
	defer func() { _ = data.Close() }()
	control := os.NewFile(uintptr(descriptors.ControlFD), "stream-test-control")
	defer func() { _ = control.Close() }()

	var result []byte
	for index := 0; ; index++ {
		frame := recvFrame(t, control)
		if end, ok := frame.Kind.(*hostedpb.StreamControl_Finished); ok {
			if end.Finished != failure.Error() || !bytes.Equal(result, payload) {
				t.Fatalf("terminal error=%q, received %d of %d bytes", end.Finished, len(result), len(payload))
			}
			return
		}
		if size := frame.GetReadyBytes(); size == 0 || size > SlotBytes {
			t.Fatalf("invalid ready frame: %v", &frame)
		}
		segment := make([]byte, frame.GetReadyBytes())
		if _, err := data.ReadAt(segment, int64(index%slotCount*SlotBytes)); err != nil {
			t.Fatal(err)
		}
		result = append(result, segment...)
		sendAck(t, control)
	}
}

func TestSharedByteStreamCloseReleasesBackpressure(t *testing.T) {
	owner, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	result := make(chan error, 1)
	descriptors, err := Start(owner, func(_ context.Context, writer *Writer) error {
		_, err := writer.Write(make([]byte, Capacity+1))
		result <- err
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	data := os.NewFile(uintptr(descriptors.MemoryFD), "stream-test-data")
	t.Cleanup(func() { _ = data.Close() })
	control := os.NewFile(uintptr(descriptors.ControlFD), "stream-test-control")
	t.Cleanup(func() { _ = control.Close() })
	for range slotCount {
		frame := recvFrame(t, control)
		if frame.GetReadyBytes() != SlotBytes {
			t.Fatalf("expected a full slot, got %v", &frame)
		}
	}
	if err := control.Close(); err != nil {
		t.Fatal(err)
	}
	select {
	case err := <-result:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("producer returned %v after the reader closed a full ring", err)
		}
	case <-owner.Done():
		t.Fatal("producer did not stop when the reader closed")
	}
}
