package anchorfile

import (
	"errors"
	"testing"
)

func TestElectionAndPublication(t *testing.T) {
	dir := t.TempDir()
	first, err := Acquire(dir)
	if err != nil {
		t.Fatal(err)
	}
	defer first.Close()
	if err := first.Publish("passthrough:///registry-a", 1); err != nil {
		t.Fatal(err)
	}
	content, err := Read(dir)
	if err != nil || content.Endpoint != "passthrough:///registry-a" || content.Term != 1 {
		t.Fatalf("首任锚不符: %+v, %v", content, err)
	}
	if _, err := Acquire(dir); !errors.Is(err, ErrHeld) {
		t.Fatalf("双编排者未被拒: %v", err)
	}
	if err := first.Close(); err != nil {
		t.Fatal(err)
	}
	if _, err := Read(dir); !errors.Is(err, ErrNoLeader) {
		t.Fatalf("死锚仍被当成活锚: %v", err)
	}
	second, err := Acquire(dir)
	if err != nil {
		t.Fatal(err)
	}
	defer second.Close()
	if err := second.Publish("passthrough:///registry-b", 2); err != nil {
		t.Fatal(err)
	}
	content, err = Read(dir)
	if err != nil || content.Endpoint != "passthrough:///registry-b" || content.Term != 2 {
		t.Fatalf("更替锚不符: %+v, %v", content, err)
	}
}
