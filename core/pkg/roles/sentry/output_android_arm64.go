//go:build android && arm64

package sentry

import (
	"bytes"
	"context"
	"fmt"

	"github.com/LukeXeon/rosetta/core/pkg/hosted/bytestream"
	"gvisor.dev/gvisor/pkg/log"
)

// StreamDescriptors transfers both reader FDs to the Kotlin role.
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

func (s *Sentry) SetLogLevel(level int64) error {
	if level < int64(log.Warning) || level > int64(log.Debug) {
		return fmt.Errorf("sentry: 无效的日志级别 %d", level)
	}
	log.SetLevel(log.Level(level))
	return nil
}
