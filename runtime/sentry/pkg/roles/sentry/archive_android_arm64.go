//go:build android && arm64

package sentry

import (
	"fmt"
	"os"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
)

func (s *Sentry) StatPath(containerID, path string) ([]byte, error) {
	runtime, err := s.current()
	if err != nil {
		return nil, err
	}
	stat, err := runtime.StatPathFor(s.done, s.runtimeContainerID(runtime, containerID), path)
	if err != nil {
		return nil, err
	}
	return proto.Marshal(stat)
}

func (s *Sentry) ArchivePath(containerID, path string, outputFD int64) ([]byte, error) {
	if outputFD < 0 {
		return nil, fmt.Errorf("sentry: 无效的归档输出描述符 %d", outputFD)
	}
	out := os.NewFile(uintptr(outputFD), "archive-out")
	defer func() { _ = out.Close() }()

	runtime, err := s.current()
	if err != nil {
		return nil, err
	}
	res, err := runtime.ArchivePathFor(s.done, s.runtimeContainerID(runtime, containerID), path, out)
	if err != nil {
		return nil, err
	}
	return proto.Marshal(res)
}

func (s *Sentry) ExtractToDir(containerID, path string, options []byte, inputFD int64) ([]byte, error) {
	if inputFD < 0 {
		return nil, fmt.Errorf("sentry: 无效的解包输入描述符 %d", inputFD)
	}
	in := os.NewFile(uintptr(inputFD), "extract-in")
	defer func() { _ = in.Close() }()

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
	// Ensure non-blocking is cleared so tar reads block normally on the pipe.
	_ = unix.SetNonblock(int(in.Fd()), false)
	res, err := runtime.ExtractToDirFor(s.done, s.runtimeContainerID(runtime, containerID), path, &opts, in)
	if err != nil {
		return nil, err
	}
	return proto.Marshal(res)
}
