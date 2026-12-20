package main

import (
	"context"
	"encoding/json"
	"fmt"
	"path/filepath"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/trades/sentry"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
)

type result struct {
	RootFS       string        `json:"rootfs"`
	Argv         []string      `json:"argv"`
	GuestExit    *int64        `json:"guest_exit"`
	Error        string        `json:"error,omitempty"`
	StartMS      float64       `json:"start_ms"`
	CheckpointMS float64       `json:"checkpoint_ms,omitempty"`
	WaitMS       float64       `json:"wait_ms"`
	ShutdownMS   float64       `json:"shutdown_ms"`
	TotalMS      float64       `json:"total_ms"`
	Children     []childResult `json:"children"`
}

type childResult struct {
	PID  int    `json:"pid"`
	Exit string `json:"exit"`
}

func run(options options) (report result, runErr error) {
	begin := time.Now()
	report.RootFS, report.Argv = options.rootfs, options.argv
	defer func() {
		report.TotalMS = float64(time.Since(begin).Nanoseconds()) / 1e6
		if runErr != nil {
			report.Error = runErr.Error()
		}
	}()
	ctx, cancel := context.WithTimeout(context.Background(), options.timeout)
	defer cancel()
	host := &session{ctx: ctx, peer: options.peer,
		logPath: options.logPath, exited: make(chan int64, 1)}
	defer func() { report.Children = host.close() }()
	spec := specs.Spec{
		Version: "1.0.2", Root: &specs.Root{Path: options.rootfs},
		Process: &specs.Process{Cwd: options.cwd, Args: options.argv,
			Env:  append([]string{"PATH=/bin:/usr/bin", "HOME=/root", "LANG=C"}, options.environment...),
			User: specs.User{UID: 0, GID: 0}},
		Mounts: []specs.Mount{
			{Type: "proc", Source: "proc", Destination: "/proc"},
			{Type: "devtmpfs", Source: "devtmpfs", Destination: "/dev"},
			{Type: "devpts", Source: "devpts", Destination: "/dev/pts"},
			{Type: "tmpfs", Source: "tmpfs", Destination: "/tmp"},
		},
	}
	encoded, err := json.Marshal(&spec)
	if err != nil {
		return report, err
	}
	trade, err := sentry.BootWithTransport("shim-hosted-program", options.dataDir, string(encoded), nil, host, nil, host.openTransport)
	if err != nil {
		return report, fmt.Errorf("sentry boot: %w", err)
	}
	stopTrade := func() { _ = goasync.AwaitVoid(context.Background(), trade.StopAsync) }
	defer stopTrade()
	stdio, err := options.stdio()
	if err != nil {
		return report, err
	}
	if options.restore != "" {
		err = goasync.AwaitVoid(ctx, func(cb goasync.VoidCompletion) goasync.CancelHandle {
			return trade.RestoreAsync(options.restore, int64(stdio[0]), int64(stdio[1]), int64(stdio[2]), cb)
		})
		if err != nil {
			return report, fmt.Errorf("sentry restore: %w", err)
		}
	} else {
		err = goasync.AwaitVoid(ctx, func(cb goasync.VoidCompletion) goasync.CancelHandle {
			return trade.StartAsync(int64(stdio[0]), int64(stdio[1]), int64(stdio[2]), cb)
		})
		if err != nil {
			return report, fmt.Errorf("sentry start/normal ELF load: %w", err)
		}
	}
	report.StartMS = float64(time.Since(begin).Nanoseconds()) / 1e6
	if options.checkpoint != "" {
		select {
		case code := <-host.exited:
			report.GuestExit = &code
			return report, fmt.Errorf("guest exited with %d before checkpoint", code)
		case <-time.After(options.checkpointAfter):
		}
		saving := time.Now()
		err = goasync.AwaitVoid(ctx, func(cb goasync.VoidCompletion) goasync.CancelHandle {
			return trade.CheckpointAsync(options.checkpoint, options.leaveRunning, cb)
		})
		if err != nil {
			return report, fmt.Errorf("sentry checkpoint: %w", err)
		}
		report.CheckpointMS = float64(time.Since(saving).Nanoseconds()) / 1e6
	}
	waiting := time.Now()
	select {
	case code := <-host.exited:
		report.GuestExit = &code
	case <-ctx.Done():
		return report, ctx.Err()
	}
	report.WaitMS = float64(time.Since(waiting).Nanoseconds()) / 1e6
	closing := time.Now()
	_ = goasync.AwaitVoid(ctx, trade.WaitDoneAsync)
	stopTrade()
	report.ShutdownMS = float64(time.Since(closing).Nanoseconds()) / 1e6
	return report, nil
}

func (o options) stdio() ([3]int, error) {
	var fds []int
	for index, name := range []string{o.stdin, o.stdout, o.stderr} {
		var fd int
		var err error
		if name == "-" {
			fd, err = unix.FcntlInt(uintptr(index), unix.F_DUPFD_CLOEXEC, 0)
		} else {
			flags := unix.O_RDONLY | unix.O_CLOEXEC
			if index != 0 {
				flags = unix.O_WRONLY | unix.O_CREAT | unix.O_TRUNC | unix.O_CLOEXEC
			}
			fd, err = unix.Open(filepath.Clean(name), flags, 0o600)
		}
		if err != nil {
			closeFDs(fds)
			return [3]int{}, err
		}
		fds = append(fds, fd)
	}
	return [3]int{fds[0], fds[1], fds[2]}, nil
}
