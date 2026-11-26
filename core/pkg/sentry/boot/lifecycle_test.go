//go:build linux || android

package boot

import (
	"context"
	"testing"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
)

// 已释放的 Kernel 不能再次被控制面调用。即使关闭前的状态快照
// 仍是 running/paused,也必须在访问 Kernel/namespace 之前拒绝。
func TestClosedRuntimeRejectsControlOperations(t *testing.T) {
	runtime := &Runtime{started: true, paused: true, initTG: &kernel.ThreadGroup{}}
	runtime.closed.Store(true)
	for name, operation := range map[string]func() error{
		"pause":             runtime.Pause,
		"resume":            runtime.Resume,
		"signal":            func() error { return runtime.Signal(9, true) },
		"signal_foreground": func() error { return runtime.SignalForeground(28) },
		"pids_limit": func() error {
			return runtime.UpdatePidsLimit(32)
		},
		"processes": func() error {
			_, err := runtime.Processes()
			return err
		},
		"read_file": func() error {
			return runtime.ReadFile(context.Background(), "/file", 0, 0, nil)
		},
		"stat_path": func() error {
			_, err := runtime.StatPath(context.Background(), "/file")
			return err
		},
		"archive_path": func() error {
			_, err := runtime.ArchivePath(context.Background(), "/file", nil)
			return err
		},
		"extract_to_dir": func() error {
			_, err := runtime.ExtractToDir(context.Background(), "/", nil, nil)
			return err
		},
		"memory_usage": func() error {
			_, err := runtime.MemoryUsage(true)
			return err
		},
		"stats": func() error {
			_, err := runtime.Stats()
			return err
		},
		"exec_signal": func() error {
			return (&ExecHandle{runtime: runtime, group: &kernel.ThreadGroup{}}).Signal(9)
		},
		"exec_signal_foreground": func() error {
			return (&ExecHandle{runtime: runtime, group: &kernel.ThreadGroup{}}).SignalForeground(28)
		},
		"exec": func() error {
			_, err := runtime.ExecStart(&specs.Process{Args: []string{"/bin/true"}}, [3]int{-1, -1, -1})
			return err
		},
	} {
		t.Run(name, func(t *testing.T) {
			if err := operation(); err == nil {
				t.Fatal("关闭后的控制操作意外成功")
			}
		})
	}
}

func TestProcessListRequiresRunningRuntime(t *testing.T) {
	for name, runtime := range map[string]*Runtime{
		"created": {},
		"stopped": {started: true, exited: true},
	} {
		t.Run(name, func(t *testing.T) {
			if _, err := runtime.Processes(); err == nil {
				t.Fatal("非运行容器意外返回进程列表")
			}
		})
	}
}
