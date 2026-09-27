//go:build android && arm64 && cgo

package executor

import (
	"context"
	"testing"

	workerpb "github.com/LukeXeon/rosetta/core/api/rosetta/worker/v1"
)

func TestCancelBeforeAddressSpaceAttach(t *testing.T) {
	server := &Server{
		containerID: "container-probe", nonce: "probe-nonce",
		ready: make(chan struct{}), done: make(chan struct{}),
	}
	_, err := server.DetachAddressSpace(context.Background(), &workerpb.DetachAddressSpaceRequest{
		ContainerId: "container-probe", Nonce: "probe-nonce",
	})
	if err != nil {
		t.Fatal(err)
	}
	runtime := &Runtime{ready: server.ready, done: server.done}
	if err := runtime.WaitAttached(context.Background()); err == nil {
		t.Fatal("已取消的 executor 仍在等待共享页")
	}
	if _, err := server.AttachAddressSpace(context.Background(), &workerpb.AttachAddressSpaceRequest{
		ContainerId: "container-probe", Nonce: "probe-nonce", NativeThreads: 1,
	}); err == nil {
		t.Fatal("已取消的 executor 仍接受共享页")
	}
}
