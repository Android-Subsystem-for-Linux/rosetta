//go:build linux || android

package bytestream

import (
	"bufio"
	"bytes"
	"context"
	"errors"
	"io"
	"os"
	"testing"
	"testing/iotest"
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	"google.golang.org/protobuf/encoding/protodelim"
	"google.golang.org/protobuf/types/known/emptypb"
)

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
	input := bufio.NewReader(control)
	ack := &hostedpb.StreamControl{Kind: &hostedpb.StreamControl_Consumed{Consumed: &emptypb.Empty{}}}

	var result []byte
	for index := 0; ; index++ {
		var frame hostedpb.StreamControl
		if err := protodelim.UnmarshalFrom(input, &frame); err != nil {
			t.Fatal(err)
		}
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
		if _, err := protodelim.MarshalTo(control, ack); err != nil {
			t.Fatal(err)
		}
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
	input := bufio.NewReader(control)
	for range slotCount {
		var frame hostedpb.StreamControl
		if err := protodelim.UnmarshalFrom(input, &frame); err != nil {
			t.Fatal(err)
		}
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
