package main

import (
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"os"
	"path"
	"path/filepath"

	specs "github.com/opencontainers/runtime-spec/specs-go"
)

// specCommand writes a host bundle whose filesystem paths refer to Android.
type specCommand struct {
	bundle, rootfs, cwd string
	args                []string
}

func (s *specCommand) parse(c *commandLine, args []string) error {
	flags := flag.NewFlagSet("runsc spec", flag.ContinueOnError)
	flags.StringVar(&s.bundle, "bundle", ".", "Mac 上写入 config.json 的现有`目录`；不覆盖已有文件")
	flags.StringVar(&s.rootfs, "rootfs", "", "Android 上已准备好的 rootfs 绝对`路径`（必填）")
	flags.StringVar(&s.cwd, "cwd", "/", "guest 进程的绝对工作`目录`")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] spec [--bundle <目录>] --rootfs <Android 绝对路径> [--cwd <guest 目录>] [-- 程序 参数...]")
	if err != nil {
		return err
	}
	if !path.IsAbs(s.rootfs) || !path.IsAbs(s.cwd) {
		return fmt.Errorf("runsc spec: rootfs 和 cwd 必须是绝对路径，rootfs=%q cwd=%q", s.rootfs, s.cwd)
	}
	if len(args) == 0 {
		args = []string{"sh"}
	}
	if args[0] == "" {
		return errors.New("runsc spec: 程序名不能为空")
	}
	s.args = args
	return nil
}

func (s *specCommand) write() error {
	spec := specs.Spec{
		Version: "1.0.2",
		Root:    &specs.Root{Path: s.rootfs, Readonly: true},
		Process: &specs.Process{
			Args: s.args, Cwd: s.cwd,
			Env: []string{"PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"},
		},
		Mounts: []specs.Mount{
			{Destination: "/proc", Type: "proc", Source: "proc"},
			{Destination: "/dev", Type: "devtmpfs", Source: "devtmpfs"},
			{Destination: "/dev/pts", Type: "devpts", Source: "devpts"},
			{Destination: "/tmp", Type: "tmpfs", Source: "tmpfs"},
		},
		Linux: &specs.Linux{Namespaces: []specs.LinuxNamespace{
			{Type: specs.PIDNamespace}, {Type: specs.MountNamespace},
			{Type: specs.UTSNamespace}, {Type: specs.IPCNamespace}, {Type: specs.NetworkNamespace},
		}},
	}
	data, err := json.MarshalIndent(spec, "", "  ")
	if err != nil {
		return fmt.Errorf("runsc spec: 编码配置: %w", err)
	}
	name := filepath.Join(s.bundle, "config.json")
	file, err := os.OpenFile(name, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o644)
	if err != nil {
		return fmt.Errorf("runsc spec: 创建 %q: %w", name, err)
	}
	_, writeErr := file.Write(append(data, '\n'))
	if err := errors.Join(writeErr, file.Close()); err != nil {
		return fmt.Errorf("runsc spec: 写入 %q: %w", name, err)
	}
	return nil
}
