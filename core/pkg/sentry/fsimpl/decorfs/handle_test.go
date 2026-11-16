//go:build linux || android

package decorfs

import (
	"testing"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/safemem"
)

func TestHostStreamTransfersDoNotBecomePositionedIO(t *testing.T) {
	var pipes [2]int
	if err := unix.Pipe2(pipes[:], unix.O_CLOEXEC|unix.O_NONBLOCK); err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(pipes[0]); _ = unix.Close(pipes[1]) }()
	ctx := context.Background()
	reader := getHandleReadWriter(ctx, &handle{fd: int32(pipes[0])})
	writer := getHandleReadWriter(ctx, &handle{fd: int32(pipes[1])})
	defer putHandleReadWriter(reader)
	defer putHandleReadWriter(writer)
	if n, err := writer.Write([]byte("ab")); err != nil || n != 2 {
		t.Fatalf("stream write: n=%d err=%v", n, err)
	}
	if n, err := writer.WriteFromBlocks(safemem.BlockSeqOf(safemem.BlockFromSafeSlice([]byte("cd")))); err != nil || n != 2 {
		t.Fatalf("second stream write: n=%d err=%v", n, err)
	}
	var data [4]byte
	if n, err := reader.Read(data[:2]); err != nil || n != 2 {
		t.Fatalf("stream read: n=%d err=%v", n, err)
	}
	if n, err := reader.ReadToBlocks(safemem.BlockSeqOf(safemem.BlockFromSafeSlice(data[2:]))); err != nil || n != 2 {
		t.Fatalf("second stream read: n=%d err=%v", n, err)
	}
	if string(data[:]) != "abcd" {
		t.Fatalf("stream data: %q", data)
	}
}
