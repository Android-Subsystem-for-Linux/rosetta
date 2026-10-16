//go:build android && arm64

package host

import (
	"sync"
	"testing"

	"github.com/LukeXeon/rosetta/core/pkg/hosted/control"
	"golang.org/x/sys/unix"
)

func TestSignalPipeCoalescesAndRecovers(t *testing.T) {
	pipe := &signalPipe{}
	if err := pipe.init(); err != nil {
		t.Fatal(err)
	}
	defer pipe.close()
	capacity, err := unix.FcntlInt(uintptr(pipe.read), unix.F_GETPIPE_SZ, 0)
	if err != nil {
		t.Fatal(err)
	}
	for range capacity + 100 {
		if err := pipe.send(); err != nil {
			t.Fatal(err)
		}
	}
	buffer := make([]byte, capacity)
	if n, err := unix.Read(pipe.read, buffer); err != nil || n != capacity {
		t.Fatalf("drain full pipe: n=%d err=%v capacity=%d", n, err, capacity)
	}
	for range 1000 {
		if err := pipe.send(); err != nil {
			t.Fatal(err)
		}
		if n, err := unix.Read(pipe.read, buffer); err != nil || n != 1 {
			t.Fatalf("notification after full pipe: n=%d err=%v", n, err)
		}
	}
	if err := unix.Close(pipe.read); err != nil {
		t.Fatal(err)
	}
	pipe.read = -1
	if err := pipe.send(); err != unix.ESRCH {
		t.Fatalf("closed receiver: %v", err)
	}
}

func TestSignalPipeConcurrentClose(t *testing.T) {
	interrupt, kill := &signalPipe{}, &signalPipe{}
	if err := interrupt.init(); err != nil {
		t.Fatal(err)
	}
	defer interrupt.close()
	if err := kill.init(); err != nil {
		t.Fatal(err)
	}
	defer kill.close()
	attachment := &Attachment{control: &control.Client{}, kill: kill,
		interrupts: map[uint64]*signalPipe{1: interrupt}}
	var workers sync.WaitGroup
	start := make(chan struct{})
	for range 8 {
		workers.Go(func() {
			<-start
			for range 1000 {
				if err := attachment.Interrupt(1); err != nil && err != unix.ESRCH {
					t.Errorf("concurrent notification: %v", err)
					return
				}
			}
		})
	}
	close(start)
	attachment.CloseControl()
	workers.Wait()
	replacement := &signalPipe{}
	if err := replacement.init(); err != nil {
		t.Fatal(err)
	}
	defer replacement.close()
	if err := attachment.Interrupt(1); err != unix.ESRCH {
		t.Fatalf("retired interrupt: %v", err)
	}
	if err := attachment.Kill(); err != unix.ESRCH {
		t.Fatalf("retired kill: %v", err)
	}
	if _, err := unix.Read(replacement.read, make([]byte, 1)); err != unix.EAGAIN {
		t.Fatalf("retired attachment touched a replacement FD: %v", err)
	}
}
