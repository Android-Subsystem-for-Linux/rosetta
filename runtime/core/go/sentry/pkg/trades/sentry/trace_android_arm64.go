//go:build android && arm64

package sentry

import (
	"bufio"
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"maps"
	"os"
	"slices"
	"strings"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/hosted/bytestream"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
	"gvisor.dev/gvisor/pkg/fd"
	"gvisor.dev/gvisor/pkg/sentry/seccheck"
	_ "gvisor.dev/gvisor/pkg/sentry/seccheck/sinks/null"
	_ "gvisor.dev/gvisor/pkg/sentry/seccheck/sinks/remote"
)

type traceCapture struct {
	socket  *fd.FD
	size    int
	reading bool
}

func (s *Sentry) CreateTrace(encoded []byte) error {
	var request hostedpb.TraceCreateRequest
	if err := proto.Unmarshal(encoded, &request); err != nil {
		return err
	}
	config, err := newTraceConfig(request.GetSession())
	if err != nil {
		return err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.checkTraceState(); err != nil {
		return err
	}
	var capture *traceCapture
	var sender *fd.FD
	if config.Sinks[0].Name == "remote" {
		capture, sender, err = openTraceCapture()
		if err != nil {
			return err
		}
		config.Sinks[0].FD = sender
	}
	err = seccheck.Create(config, request.Force)
	// Upstream removes a replaced session even if constructing the new one fails.
	if request.Force {
		s.closeTraceLocked()
	}
	if err != nil {
		if capture != nil {
			_ = sender.Close()
			_ = capture.socket.Close()
		}
		return err
	}
	s.trace = capture
	return nil
}

func newTraceConfig(input *hostedpb.TraceSessionConfig) (*seccheck.SessionConfig, error) {
	if input.GetName() != seccheck.DefaultSessionName {
		return nil, fmt.Errorf("sentry: trace 会话名称须为 %q，收到 %q", seccheck.DefaultSessionName, input.GetName())
	}
	if len(input.Sinks) != 1 {
		return nil, fmt.Errorf("sentry: trace 会话需要一个 sink，收到 %d 个", len(input.Sinks))
	}
	sink := input.Sinks[0]
	config := &seccheck.SessionConfig{
		Name: input.Name, IgnoreMissing: input.IgnoreMissing,
		Sinks: []seccheck.SinkConfig{{Name: sink.GetName()}},
	}
	switch sink.GetName() {
	case "remote":
		remote := sink.GetConfig()
		options := map[string]any{"retries": float64(remote.GetRetries())}
		if value := remote.GetBackoff(); value != "" {
			options["backoff"] = value
		}
		if value := remote.GetBackoffMax(); value != "" {
			options["backoff_max"] = value
		}
		config.Sinks[0].Config = options
	case "null":
		if sink.GetConfig() != nil {
			return nil, errors.New("sentry: null trace sink 不接受 config")
		}
	default:
		return nil, fmt.Errorf("sentry: 不支持的 trace sink %q", sink.GetName())
	}
	if options := input.GetOptions(); options != nil && options.ExecveHashCacheCapacity != nil {
		config.Options = map[string]any{"execve_hash_cache_capacity": int(options.GetExecveHashCacheCapacity())}
	}
	for _, point := range input.Points {
		config.Points = append(config.Points, seccheck.PointConfig{
			Name: point.GetName(), OptionalFields: point.GetOptionalFields(), ContextFields: point.GetContextFields(),
		})
	}
	return config, nil
}

func openTraceCapture() (*traceCapture, *fd.FD, error) {
	sockets, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_NONBLOCK|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, nil, fmt.Errorf("sentry: trace socket: %w", err)
	}
	// The kernel cannot queue a packet larger than the sender's SO_SNDBUF.
	size, err := unix.GetsockoptInt(sockets[0], unix.SOL_SOCKET, unix.SO_SNDBUF)
	if err != nil {
		closeFDs(sockets[:])
		return nil, nil, fmt.Errorf("sentry: trace SO_SNDBUF: %w", err)
	}
	return &traceCapture{socket: fd.New(sockets[1]), size: size}, fd.New(sockets[0]), nil
}

func (s *Sentry) checkTraceState() error {
	if s.stopping || (s.status != hostedpb.ContainerStatus_CONTAINER_RUNNING &&
		s.status != hostedpb.ContainerStatus_CONTAINER_PAUSED) {
		return fmt.Errorf("sentry: 容器 %q 未运行，不能管理 trace", s.containerID)
	}
	return nil
}

func (s *Sentry) DeleteTrace(name string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.checkTraceState(); err != nil {
		return err
	}
	if err := seccheck.Delete(name); err != nil {
		return err
	}
	s.closeTraceLocked()
	return nil
}

func (s *Sentry) closeTrace() {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.trace != nil {
		_ = seccheck.Delete(seccheck.DefaultSessionName)
		s.closeTraceLocked()
	}
}

func (s *Sentry) closeTraceLocked() {
	if s.trace != nil {
		_ = s.trace.socket.Close()
		s.trace = nil
	}
}

func (s *Sentry) ListTrace() ([]byte, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.checkTraceState(); err != nil {
		return nil, err
	}
	var sessions []seccheck.SessionConfig
	seccheck.List(&sessions)
	result := new(hostedpb.TraceSessionList)
	for _, session := range sessions {
		entry := &hostedpb.TraceSessionList_Session{Name: session.Name}
		for _, sink := range session.Sinks {
			entry.Sinks = append(entry.Sinks, &hostedpb.TraceSessionList_Session_Sink{
				Name: sink.Name, DroppedCount: sink.Status.DroppedCount,
			})
		}
		result.Sessions = append(result.Sessions, entry)
	}
	return proto.Marshal(result)
}

func (s *Sentry) TraceMetadata() (StreamDescriptors, error) {
	seccheck.Initialize()
	return s.startStream(func(_ context.Context, out *bytestream.Writer) error {
		text := bufio.NewWriterSize(out, bytestream.SlotBytes)
		if _, err := fmt.Fprintf(text, "POINTS (%d)\n", len(seccheck.Points)); err != nil {
			return err
		}
		for _, name := range slices.Sorted(maps.Keys(seccheck.Points)) {
			point := seccheck.Points[name]
			if _, err := fmt.Fprintf(text, "Name: %s, optional fields: [%s], context fields: [%s]\n",
				name, traceFieldNames(point.OptionalFields), traceFieldNames(point.ContextFields)); err != nil {
				return err
			}
		}
		if _, err := fmt.Fprintf(text, "\nSINKS (%d)\n", len(seccheck.Sinks)); err != nil {
			return err
		}
		for _, name := range slices.Sorted(maps.Keys(seccheck.Sinks)) {
			if _, err := fmt.Fprintf(text, "Name: %s\n", name); err != nil {
				return err
			}
		}
		return text.Flush()
	})
}

func traceFieldNames(fields []seccheck.FieldDesc) string {
	names := make([]string, 0, len(fields))
	for _, field := range fields {
		names = append(names, field.Name)
	}
	return strings.Join(names, "|")
}

func (s *Sentry) StreamTrace() (StreamDescriptors, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.checkTraceState(); err != nil {
		return StreamDescriptors{}, err
	}
	capture := s.trace
	if capture == nil {
		return StreamDescriptors{}, fmt.Errorf("sentry: 容器 %q 没有 remote trace sink", s.containerID)
	}
	if capture.reading {
		return StreamDescriptors{}, fmt.Errorf("sentry: 容器 %q 已有 trace 读者", s.containerID)
	}
	// The reader owns a duplicate so cancellation does not close the session's socket.
	raw, err := unix.FcntlInt(uintptr(capture.socket.FD()), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		return StreamDescriptors{}, err
	}
	reader := os.NewFile(uintptr(raw), "sentry-trace")
	capture.reading = true
	descriptors, err := s.startStream(func(ctx context.Context, out *bytestream.Writer) error {
		defer func() {
			s.mu.Lock()
			capture.reading = false
			s.mu.Unlock()
		}()
		return capture.copy(ctx, out, reader)
	})
	if err != nil {
		capture.reading = false
		_ = reader.Close()
	}
	return descriptors, err
}

func (c *traceCapture) copy(ctx context.Context, out io.Writer, reader *os.File) error {
	defer func() { _ = reader.Close() }()
	stop := context.AfterFunc(ctx, func() { _ = reader.Close() })
	defer stop()
	frame := make([]byte, 4+c.size)
	for {
		n, err := reader.Read(frame[4:])
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return err
		}
		binary.LittleEndian.PutUint32(frame, uint32(n))
		if _, err := out.Write(frame[:4+n]); err != nil {
			return err
		}
	}
}
