//go:build linux || android

package host

import (
	"context"
	"fmt"
	"path/filepath"
	"time"

	"golang.org/x/sys/unix"

	"github.com/LukeXeon/rosetta/core/pkg/workers/gofer"
)

type GoferSource struct {
	Path     string
	ReadOnly bool
}

type GoferMount struct {
	FD     int
	IsFile bool
}

type GoferAttachment struct {
	WorkerID string
	Mounts   []GoferMount
	client   *gofer.Client
}

func (a *GoferAttachment) Close() error {
	if a == nil {
		return nil
	}
	for i, mount := range a.Mounts {
		if mount.FD >= 0 {
			_ = unix.Close(mount.FD)
			a.Mounts[i].FD = -1
		}
	}
	return a.client.Close()
}

// AttachGofer 请求 Kotlin 创建 gofer Service；每个 OCI 挂载经一次
// Kratos FD 会合交付一个 LISAFS socket，避开控制 RPC 的 FD 数量上限。
func (h *Host) AttachGofer(ctx context.Context, sources []GoferSource) (*GoferAttachment, error) {
	if len(sources) == 0 || len(sources) > 256 || !filepath.IsAbs(sources[0].Path) {
		return nil, fmt.Errorf("host: gofer 根或挂载数量非法")
	}
	for _, source := range sources {
		if !filepath.IsAbs(source.Path) {
			return nil, fmt.Errorf("host: bind 源须为绝对路径")
		}
	}
	bounded, cancel := context.WithTimeout(ctx, 150*time.Second)
	defer cancel()
	nonce, err := randomToken()
	if err != nil {
		return nil, err
	}
	requestID, err := randomToken()
	if err != nil {
		return nil, err
	}
	waiter, err := h.runtime.Broker().Expect(bounded, h.containerID, nonce)
	if err != nil {
		return nil, err
	}
	defer waiter.Cancel()
	exhausted, err := h.spawner.SpawnWorker(bounded, "gofer", h.containerID,
		h.runtime.Endpoint(), nonce, sources[0].Path, requestID)
	if err != nil {
		return nil, err
	}
	if exhausted {
		return nil, fmt.Errorf("host: Android gofer worker 名额已满")
	}
	announcement, err := waiter.Wait()
	if err != nil {
		return nil, err
	}
	client, err := gofer.NewClient(bounded, announcement.WorkerID)
	if err != nil {
		return nil, err
	}
	attachment := &GoferAttachment{WorkerID: announcement.WorkerID, client: client}
	good := false
	defer func() {
		if !good {
			_ = attachment.Close()
		}
	}()
	for index, source := range sources {
		sockets, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
		if err != nil {
			return nil, err
		}
		isFile, err := client.AttachMount(bounded, h.containerID, nonce,
			source.Path, uint32(index), uint32(len(sources)), source.ReadOnly, sockets[1])
		// 原 socketFD 只关闭本地描述符，SCM_RIGHTS 副本仍有效。
		_ = unix.Close(sockets[1])
		if err != nil {
			_ = unix.Close(sockets[0])
			return nil, err
		}
		attachment.Mounts = append(attachment.Mounts, GoferMount{FD: sockets[0], IsFile: isFile})
	}
	good = true
	return attachment, nil
}
