//go:build android && arm64

package sentry

import (
	"context"

	"github.com/LukeXeon/rosetta/core/pkg/hosted/bytestream"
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
