//go:build android && arm64

package sentry

import (
	"context"
	"fmt"
	"os"
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
)

func (s *Sentry) StatPath(ctx context.Context, containerID, path string) ([]byte, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	runtime, err := s.current()
	if err != nil {
		return nil, err
	}
	callCtx, cancel := s.callContext(ctx)
	defer cancel()
	stat, err := runtime.StatPathFor(callCtx, s.runtimeContainerID(runtime, containerID), path)
	if err != nil {
		return nil, s.wrapCallErr(ctx, err)
	}
	return proto.Marshal(stat)
}

func (s *Sentry) ReadPath(ctx context.Context, containerID, path string, maxBytes int64) ([]byte, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	runtime, err := s.current()
	if err != nil {
		return nil, err
	}
	callCtx, cancel := s.callContext(ctx)
	defer cancel()
	content, err := runtime.ReadPathFor(callCtx, s.runtimeContainerID(runtime, containerID), path, maxBytes)
	if err != nil {
		return nil, s.wrapCallErr(ctx, err)
	}
	return proto.Marshal(content)
}

func (s *Sentry) ArchivePath(ctx context.Context, containerID, path string, outputFD int64) ([]byte, error) {
	if outputFD < 0 {
		return nil, fmt.Errorf("sentry: 无效的归档输出描述符 %d", outputFD)
	}
	// Register pipes/sockets with Go's runtime netpoller so SetWriteDeadline
	// immediately unblocks a stalled pipe write when callCtx is canceled.
	_ = unix.SetNonblock(int(outputFD), true)
	out := os.NewFile(uintptr(outputFD), "archive-out")
	defer func() { _ = out.Close() }()

	if err := ctx.Err(); err != nil {
		return nil, err
	}
	runtime, err := s.current()
	if err != nil {
		return nil, err
	}
	callCtx, cancel := s.callContext(ctx)
	defer cancel()
	stopWrite := context.AfterFunc(callCtx, func() {
		_ = out.SetWriteDeadline(time.Unix(1, 0))
	})
	defer stopWrite()
	res, err := runtime.ArchivePathFor(callCtx, s.runtimeContainerID(runtime, containerID), path, out)
	if err != nil {
		return nil, s.wrapCallErr(ctx, err)
	}
	return proto.Marshal(res)
}

func (s *Sentry) ExtractToDir(
	ctx context.Context,
	containerID, path string,
	options []byte,
	inputFD int64,
) ([]byte, error) {
	if inputFD < 0 {
		return nil, fmt.Errorf("sentry: 无效的解包输入描述符 %d", inputFD)
	}
	// Register pipes/sockets with Go's runtime netpoller before os.NewFile
	// (without calling in.Fd(), which would revert to blocking mode): tar
	// reads still block normally on data, and SetReadDeadline unblocks them
	// immediately on cancellation.
	_ = unix.SetNonblock(int(inputFD), true)
	in := os.NewFile(uintptr(inputFD), "extract-in")
	defer func() { _ = in.Close() }()

	if err := ctx.Err(); err != nil {
		return nil, err
	}
	var opts hostedpb.ExtractOptions
	if len(options) > 0 {
		if err := proto.Unmarshal(options, &opts); err != nil {
			return nil, fmt.Errorf("sentry: 解析 extract 选项: %w", err)
		}
	}
	runtime, err := s.current()
	if err != nil {
		return nil, err
	}
	callCtx, cancel := s.callContext(ctx)
	defer cancel()
	stopRead := context.AfterFunc(callCtx, func() {
		_ = in.SetReadDeadline(time.Unix(1, 0))
	})
	defer stopRead()
	res, err := runtime.ExtractToDirFor(callCtx, s.runtimeContainerID(runtime, containerID), path, &opts, in)
	if err != nil {
		return nil, s.wrapCallErr(ctx, err)
	}
	return proto.Marshal(res)
}
