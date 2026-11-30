package runsc

import (
	"errors"
	"flag"
	"fmt"
	"path"
	"strings"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	runscpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/runsc"
)

func (c *commandLine) parseExec(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc exec", flag.ContinueOnError)
	request := new(hostedpb.ExecOverrides)
	flags.Func("cwd", "覆盖 guest 工作目录（绝对路径）", func(dir string) error {
		if !path.IsAbs(dir) {
			return fmt.Errorf("guest 工作目录 %q 不是绝对路径", dir)
		}
		request.Cwd = dir
		return nil
	})
	flags.Func("env", "添加或覆盖环境变量`名称=值`，可重复指定", func(entry string) error {
		if strings.IndexByte(entry, '=') <= 0 {
			return errors.New("环境变量应为名称=值")
		}
		request.Env = append(request.Env, entry)
		return nil
	})
	args, err := c.parseFlags(flags, args,
		"runsc [全局选项] exec [--cwd <guest 目录>] [--env <名称=值>]... <容器 ID> [--] <命令> [参数...]")
	if err != nil {
		return nil, err
	}
	if len(args) == 0 || args[0] == "" {
		return nil, fmt.Errorf("runsc exec: 缺容器 ID，收到 %q", args)
	}
	request.Argv = args[1:]
	if len(request.Argv) > 0 && request.Argv[0] == "--" {
		request.Argv = request.Argv[1:]
	}
	if len(request.Argv) == 0 {
		return nil, fmt.Errorf("runsc exec: 容器 %q 缺命令", args[0])
	}
	return &runscpb.Start{Command: &runscpb.Start_Exec{Exec: &runscpb.Exec{
		ContainerId: args[0],
		Request:     &hostedpb.ExecRequest{Process: &hostedpb.ExecRequest_Overrides{Overrides: request}},
	}}}, nil
}
