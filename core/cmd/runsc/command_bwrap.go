package main

import (
	"errors"
	"flag"
	"fmt"
	"maps"
	"path"
	"slices"
	"strings"

	runscpb "github.com/LukeXeon/rosetta/core/api/rosetta/runsc"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

const bwrapUsage = `runsc [全局选项] bwrap [选项] -- <guest 程序绝对路径> [参数...]
  --ro-bind <Android 源> <guest 目标>  只读挂载；目标 / 使用该目录作为根
  --bind <Android 源> <guest 目标>     可写挂载；目标 / 使用该目录作为根
  --tmpfs <guest 目录>                 挂载 tmpfs
  --proc <guest 目录>                  挂载 procfs
  --dev <guest 目录>                   挂载 devtmpfs
  --chdir <guest 目录>                 设置工作目录，默认 /
  --setenv <名称> <值>                  设置环境变量
  --unsetenv <名称>                     删除环境变量
  --clearenv                           清空当前环境变量`

type bwrapCommand struct {
	root        *specs.Root
	cwd         string
	mounts      []specs.Mount
	environment map[string]string
}

func (c *commandLine) parseBwrap(args []string) (*runscpb.Start, error) {
	bwrap := bwrapCommand{cwd: "/", environment: make(map[string]string)}
	for len(args) > 0 && args[0] != "--" && strings.HasPrefix(args[0], "-") {
		option := args[0]
		args = args[1:]
		switch option {
		case "-h", "--help":
			if _, err := fmt.Fprintln(c.output, bwrapUsage); err != nil {
				return nil, err
			}
			return nil, flag.ErrHelp
		case "--clearenv":
			clear(bwrap.environment)
			continue
		}
		count := 1
		switch option {
		case "--ro-bind", "--bind", "--setenv":
			count = 2
		case "--tmpfs", "--proc", "--dev", "--chdir", "--unsetenv":
		default:
			return nil, fmt.Errorf("runsc bwrap: 不支持选项 %q", option)
		}
		if len(args) < count {
			return nil, fmt.Errorf("runsc bwrap: %s 需要 %d 个参数", option, count)
		}
		if err := bwrap.apply(option, args[:count]); err != nil {
			return nil, fmt.Errorf("runsc bwrap: %s: %w", option, err)
		}
		args = args[count:]
	}
	if len(args) > 0 && args[0] == "--" {
		args = args[1:]
	}
	if bwrap.root == nil {
		return nil, errors.New("runsc bwrap: 需要 --ro-bind 或 --bind 指定目标 /")
	}
	if len(args) == 0 || !path.IsAbs(args[0]) {
		return nil, fmt.Errorf("runsc bwrap: 需要 guest 程序的绝对路径，收到 %q", args)
	}
	base := specCommand{rootfs: bwrap.root.Path, cwd: bwrap.cwd, args: args}
	spec := base.spec()
	spec.Root = bwrap.root
	spec.Mounts = bwrap.mounts
	spec.Process.Env = nil
	for _, name := range slices.Sorted(maps.Keys(bwrap.environment)) {
		spec.Process.Env = append(spec.Process.Env, name+"="+bwrap.environment[name])
	}
	return c.runSpec("bwrap", spec, false)
}

func (b *bwrapCommand) apply(option string, values []string) error {
	first := values[0]
	if option == "--setenv" || option == "--unsetenv" {
		if first == "" || strings.Contains(first, "=") {
			return fmt.Errorf("无效的环境变量名 %q", first)
		}
		if option == "--setenv" {
			b.environment[first] = values[1]
		} else {
			delete(b.environment, first)
		}
		return nil
	}
	if !path.IsAbs(first) {
		return fmt.Errorf("%q 不是绝对路径", first)
	}
	if option == "--chdir" {
		b.cwd = first
		return nil
	}
	mount := specs.Mount{Destination: path.Clean(first)}
	switch option {
	case "--ro-bind", "--bind":
		if !path.IsAbs(values[1]) {
			return fmt.Errorf("挂载目标 %q 不是 guest 绝对路径", values[1])
		}
		mount = specs.Mount{Type: "bind", Source: first, Destination: path.Clean(values[1])}
		readonly := option == "--ro-bind"
		if mount.Destination == "/" {
			if b.root != nil {
				return errors.New("只能指定一个根挂载")
			}
			b.root = &specs.Root{Path: first, Readonly: readonly}
			return nil
		}
		if readonly {
			mount.Options = []string{"ro"}
		}
	case "--tmpfs":
		mount.Type = "tmpfs"
	case "--proc":
		mount.Type = "proc"
	case "--dev":
		mount.Type = "devtmpfs"
	}
	if mount.Destination == "/" {
		return errors.New("目标 / 只接受 --bind 或 --ro-bind")
	}
	b.mounts = append(b.mounts, mount)
	return nil
}
