//go:build android && arm64

package sentry

import (
	"bytes"
	"context"
	"fmt"
	"os"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/goasync"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
)

func (s *Sentry) StatPathAsync(containerID, path string, cb goasync.BytesCompletion) goasync.CancelHandle {
	return goasync.RunBytes(cb, func(ctx context.Context) ([]byte, error) {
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
	})
}

func (s *Sentry) ArchivePathAsync(containerID, path string, outputFD int64, cb goasync.BytesCompletion) goasync.CancelHandle {
	return goasync.RunBytes(cb, func(ctx context.Context) ([]byte, error) {
		if outputFD < 0 {
			return nil, fmt.Errorf("sentry: 无效的归档输出描述符 %d", outputFD)
		}
		out := os.NewFile(uintptr(outputFD), "archive-out")
		defer func() { _ = out.Close() }()

		runtime, err := s.current()
		if err != nil {
			return nil, err
		}
		callCtx, cancel := s.callContext(ctx)
		defer cancel()
		res, err := runtime.ArchivePathFor(callCtx, s.runtimeContainerID(runtime, containerID), path, out)
		if err != nil {
			return nil, s.wrapCallErr(ctx, err)
		}
		return proto.Marshal(res)
	})
}

func (s *Sentry) ExtractToDirAsync(
	containerID, path string,
	options []byte,
	inputFD int64,
	cb goasync.BytesCompletion,
) goasync.CancelHandle {
	optionsCopy := bytes.Clone(options)
	return goasync.RunBytes(cb, func(ctx context.Context) ([]byte, error) {
		if inputFD < 0 {
			return nil, fmt.Errorf("sentry: 无效的解包输入描述符 %d", inputFD)
		}
		in := os.NewFile(uintptr(inputFD), "extract-in")
		defer func() { _ = in.Close() }()

		var opts hostedpb.ExtractOptions
		if len(optionsCopy) > 0 {
			if err := proto.Unmarshal(optionsCopy, &opts); err != nil {
				return nil, fmt.Errorf("sentry: 解析 extract 选项: %w", err)
			}
		}
		runtime, err := s.current()
		if err != nil {
			return nil, err
		}
		// Ensure non-blocking is cleared so tar reads block normally on the pipe.
		_ = unix.SetNonblock(int(in.Fd()), false)
		callCtx, cancel := s.callContext(ctx)
		defer cancel()
		res, err := runtime.ExtractToDirFor(callCtx, s.runtimeContainerID(runtime, containerID), path, &opts, in)
		if err != nil {
			return nil, s.wrapCallErr(ctx, err)
		}
		return proto.Marshal(res)
	})
}
