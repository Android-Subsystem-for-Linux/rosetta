//go:build linux

package control

import (
	"net"
	"testing"
)

func TestPressureMailboxCoalescesAndRejectsInvalidFrames(t *testing.T) {
	left, right := net.Pipe()
	defer func() { _ = left.Close(); _ = right.Close() }()
	client := Client{socket: left, snapshotWake: make(chan struct{}, 1)}
	for count := uint32(1); count <= 1000; count++ {
		if failure := client.fdSnapshot(1024, count, 64); failure != nil {
			t.Fatal(failure)
		}
	}
	if len(client.snapshotWake) != 1 {
		t.Fatal("notification queue grew with the burst")
	}
	if pressure := client.TakeSnapshot(); pressure == nil || pressure.OpenCount != 1000 {
		t.Fatal("latest pressure was lost")
	}
	if client.TakeSnapshot() != nil {
		t.Fatal("mailbox was not drained")
	}
	for _, fields := range [][3]uint32{{1 << 31, 100, 64}, {1024, 1 << 31, 64}, {1024, 100, 0}, {1024, 100, 1 << 31}} {
		if failure := client.fdSnapshot(fields[0], fields[1], fields[2]); failure == nil {
			t.Fatalf("invalid pressure accepted: %v", fields)
		}
		if client.TakeSnapshot() != nil {
			t.Fatal("invalid frame changed mailbox")
		}
	}
	// A kernel soft limit may legitimately be lowered below the open count,
	// including zero. The persistent native sampler can still report it.
	if failure := client.fdSnapshot(0, 100, 64); failure != nil {
		t.Fatal(failure)
	}
}
