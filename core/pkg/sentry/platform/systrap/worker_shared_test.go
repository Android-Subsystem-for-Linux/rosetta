//go:build android && arm64

package systrap

import (
	"testing"
	"unsafe"

	"golang.org/x/sys/unix"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
)

func TestAndroidSharedSystrapLayout(t *testing.T) {
	shared, err := newAndroidShared()
	if err != nil {
		t.Fatal(err)
	}
	defer shared.close()
	if shared.queue.start != shared.queue.end || shared.queue.ringbuffer[0] != uint64(invalidContextID) {
		t.Fatal("systrap 队列初态非法")
	}
	const id = 7
	slot := shared.threadContext(id)
	if uintptr(unsafe.Pointer(slot))%sysmsg.AllocatedSizeofThreadContextStruct != 0 {
		t.Fatal("ThreadContext 未按原版槽对齐")
	}
	slot.Debug = 0x12345678
	second, err := unix.Mmap(shared.contextsFD, 0, len(shared.contextsMap), unix.PROT_READ, unix.MAP_SHARED)
	if err != nil {
		t.Fatal(err)
	}
	defer unix.Munmap(second)
	other := (*sysmsg.ThreadContext)(unsafe.Pointer(&second[id*int(sysmsg.AllocatedSizeofThreadContextStruct)]))
	if other.Debug != slot.Debug {
		t.Fatal("跨映射 ThreadContext 数据未共享")
	}
	if shared.syscall.sentryMessage.state != 0 || shared.courierFD < 0 {
		t.Fatal("syscall 请求页或 FD 通道初态非法")
	}
}
