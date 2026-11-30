package runsc

import (
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"os"
	"path"
	"path/filepath"

	runscpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/runsc"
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
	s.processFlags(flags, "rootfs")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] spec [--bundle <目录>] --rootfs <Android 绝对路径> [--cwd <guest 目录>] [-- 程序 参数...]")
	if err != nil {
		return err
	}
	if len(args) == 0 {
		args = []string{"sh"}
	}
	return s.setProcess(flags.Name(), args)
}

func (s *specCommand) processFlags(flags *flag.FlagSet, rootFlag string) {
	flags.StringVar(&s.rootfs, rootFlag, "", "Android 上已准备好的 rootfs 绝对`路径`（必填）")
	flags.StringVar(&s.cwd, "cwd", "/", "guest 进程的绝对工作`目录`")
}

func (s *specCommand) setProcess(command string, args []string) error {
	if !path.IsAbs(s.rootfs) || !path.IsAbs(s.cwd) {
		return fmt.Errorf("%s: rootfs 和 cwd 必须是绝对路径，rootfs=%q cwd=%q", command, s.rootfs, s.cwd)
	}
	if len(args) == 0 || args[0] == "" {
		return fmt.Errorf("%s: 缺少程序名", command)
	}
	s.args = args
	return nil
}

func (s *specCommand) spec() specs.Spec {
	return specs.Spec{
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
}

func (c *commandLine) runSpec(name string, spec specs.Spec, detach bool) (*runscpb.Start, error) {
	annotations, err := c.networkAnnotations(spec.Annotations)
	if err != nil {
		return nil, fmt.Errorf("runsc %s: %w", name, err)
	}
	spec.Annotations = annotations
	data, err := json.Marshal(spec)
	if err != nil {
		return nil, fmt.Errorf("runsc %s: 编码配置: %w", name, err)
	}
	suffix, err := token()
	if err != nil {
		return nil, fmt.Errorf("runsc %s: 生成容器 ID: %w", name, err)
	}
	id := name + "-" + suffix
	if detach {
		c.retainedID = id
	}
	return &runscpb.Start{Command: &runscpb.Start_Run{Run: &runscpb.Run{
		Container: &runscpb.ContainerConfig{ContainerId: id, SpecJson: string(data)},
		Detach:    detach,
	}}}, nil
}

func (s *specCommand) write() error {
	data, err := json.MarshalIndent(s.spec(), "", "  ")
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
