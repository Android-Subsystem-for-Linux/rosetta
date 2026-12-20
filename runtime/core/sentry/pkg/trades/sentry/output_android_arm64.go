//go:build android && arm64

package sentry

import (
	"bytes"
	"context"
	"fmt"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/bytestream"
	"google.golang.org/protobuf/proto"
	"gvisor.dev/gvisor/pkg/log"
)

// StreamDescriptors transfers both reader FDs to the Kotlin trade.
type StreamDescriptors struct {
	reader bytestream.Reader
}

func (s *StreamDescriptors) MemoryFD() int  { return s.reader.MemoryFD }
func (s *StreamDescriptors) ControlFD() int { return s.reader.ControlFD }
func (*StreamDescriptors) Capacity() int    { return bytestream.Capacity }
func (*StreamDescriptors) SlotBytes() int   { return bytestream.SlotBytes }

func (s *Sentry) startStream(produce func(context.Context, *bytestream.Writer) error) (*StreamDescriptors, error) {
	reader, err := bytestream.Start(s.done, produce)
	if err != nil {
		return nil, err
	}
	return &StreamDescriptors{reader: reader}, nil
}

func (s *Sentry) ReadFile(name string, offset, size int64) (*StreamDescriptors, error) {
	runtime, err := s.current()
	if err != nil {
		return nil, err
	}
	return s.startStream(func(ctx context.Context, output *bytestream.Writer) error {
		return runtime.ReadFile(ctx, name, offset, size, output.CopyFrom)
	})
}

// DumpStacks returns the Go goroutine stacks of this Sentry.
func (s *Sentry) DumpStacks() (*StreamDescriptors, error) {
	return s.startStream(func(ctx context.Context, output *bytestream.Writer) error {
		return output.CopyFrom(ctx, bytes.NewReader(log.Stacks(true)))
	})
}

func (s *Sentry) Profile(data []byte) (*StreamDescriptors, error) {
	var request hostedpb.ProfileRequest
	if err := proto.Unmarshal(data, &request); err != nil {
		return nil, fmt.Errorf("sentry: 解析 profile 参数: %w", err)
	}
	duration := request.GetDurationNanos()
	switch kind := request.GetKind(); kind {
	case hostedpb.ProfileRequest_CPU, hostedpb.ProfileRequest_BLOCK, hostedpb.ProfileRequest_MUTEX, hostedpb.ProfileRequest_TRACE:
		if duration <= 0 {
			return nil, fmt.Errorf("sentry: %s profile 需要正的采集时长，收到 %d ns", kind, duration)
		}
	case hostedpb.ProfileRequest_HEAP:
		if duration < 0 {
			return nil, fmt.Errorf("sentry: heap profile 延迟必须非负，收到 %d ns", duration)
		}
	case hostedpb.ProfileRequest_GOROUTINE:
		if duration != 0 {
			return nil, fmt.Errorf("sentry: goroutine profile 不接受采集时长，收到 %d ns", duration)
		}
	default:
		return nil, fmt.Errorf("sentry: 无效的 profile 类型 %d", kind)
	}
	runtime, err := s.current()
	if err != nil {
		return nil, err
	}
	return s.startStream(func(ctx context.Context, output *bytestream.Writer) error {
		return runtime.Profile(ctx, &request, output)
	})
}

func (*Sentry) SetLogLevel(level int64) error {
	if level < int64(log.Warning) || level > int64(log.Debug) {
		return fmt.Errorf("sentry: 无效的日志级别 %d", level)
	}
	log.SetLevel(log.Level(level))
	return nil
}
