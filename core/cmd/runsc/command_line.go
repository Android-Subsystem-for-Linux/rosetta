package main

import (
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	runscpb "github.com/LukeXeon/rosetta/core/api/rosetta/runsc/v1"
)

const commandUsage = `runsc [--device <序列号>] <命令> [选项] [参数]

命令:
  run [--bundle <目录>] <容器 ID>
  exec <容器 ID> [--] <命令> [参数...]
  kill [--all] <容器 ID> [信号]
  state | delete | pause | resume <容器 ID>
  list
  help [命令]

全局选项必须放在子命令前，子命令选项必须放在容器 ID 前。
使用 runsc <命令> --help 查看命令帮助。`

type commandLine struct {
	device string
	output io.Writer
}

func (c *commandLine) parse(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc", flag.ContinueOnError)
	flags.Func("device", "adb 设备`序列号`；优先于 ANDROID_SERIAL，缺省由 adb 选择", func(value string) error {
		if value == "" {
			return errors.New("设备序列号不能为空")
		}
		c.device = value
		return nil
	})
	args, err := c.parseFlags(flags, args, commandUsage)
	if err != nil {
		return nil, err
	}
	if len(args) == 0 {
		return nil, errors.New("runsc: 缺子命令；使用 runsc --help 查看用法")
	}
	name, args := args[0], args[1:]
	if name == "help" {
		if len(args) > 1 {
			return nil, fmt.Errorf("runsc help: 至多指定一个命令，收到 %q", args)
		}
		if len(args) == 0 {
			_, err := c.parseFlags(flags, []string{"--help"}, commandUsage)
			return nil, err
		}
		name, args = args[0], []string{"--help"}
	}
	switch name {
	case "run":
		return c.parseRun(args)
	case "exec":
		return c.parseExec(args)
	case "kill":
		return c.parseKill(args)
	case "state", "delete", "pause", "resume", "list":
		return c.parseControl(name, args)
	default:
		return nil, fmt.Errorf("runsc: 未知子命令 %q", name)
	}
}

func (c *commandLine) parseFlags(flags *flag.FlagSet, args []string, usage string) ([]string, error) {
	flags.SetOutput(io.Discard)
	if err := flags.Parse(args); err != nil {
		if !errors.Is(err, flag.ErrHelp) {
			return nil, fmt.Errorf("%s: %w", flags.Name(), err)
		}
		var options strings.Builder
		flags.SetOutput(&options)
		flags.PrintDefaults()
		if _, writeErr := fmt.Fprintf(c.output, "用法: %s\n%s", usage, options.String()); writeErr != nil {
			return nil, writeErr
		}
		return nil, flag.ErrHelp
	}
	return flags.Args(), nil
}

func (c *commandLine) parseRun(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc run", flag.ContinueOnError)
	bundle := flags.String("bundle", ".", "Mac 上包含 config.json 的 bundle `目录`")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] run [--bundle <目录>] <容器 ID>")
	if err != nil {
		return nil, err
	}
	if len(args) != 1 || args[0] == "" {
		return nil, fmt.Errorf("runsc run: 需要一个容器 ID，收到 %q", args)
	}
	path := filepath.Join(*bundle, "config.json")
	spec, err := os.ReadFile(path)
	if err != nil {
		return nil, fmt.Errorf("runsc run: 读取配置 %q: %w", path, err)
	}
	return &runscpb.Start{Command: &runscpb.Start_Run{Run: &runscpb.Run{
		ContainerId: args[0], SpecJson: string(spec),
	}}}, nil
}

func (c *commandLine) parseExec(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc exec", flag.ContinueOnError)
	args, err := c.parseFlags(flags, args, "runsc [全局选项] exec <容器 ID> [--] <命令> [参数...]")
	if err != nil {
		return nil, err
	}
	if len(args) == 0 || args[0] == "" {
		return nil, fmt.Errorf("runsc exec: 缺容器 ID，收到 %q", args)
	}
	command := args[1:]
	if len(command) > 0 && command[0] == "--" {
		command = command[1:]
	}
	if len(command) == 0 {
		return nil, fmt.Errorf("runsc exec: 容器 %q 缺命令", args[0])
	}
	return &runscpb.Start{Command: &runscpb.Start_Exec{Exec: &runscpb.Exec{
		ContainerId: args[0], Argv: command,
	}}}, nil
}

func (c *commandLine) parseKill(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc kill", flag.ContinueOnError)
	all := flags.Bool("all", false, "向容器内全部进程发送信号")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] kill [--all] <容器 ID> [信号，默认 TERM]")
	if err != nil {
		return nil, err
	}
	if len(args) < 1 || len(args) > 2 || args[0] == "" {
		return nil, fmt.Errorf("runsc kill: 需要容器 ID 和可选信号，收到 %q", args)
	}
	kill := &runscpb.Kill{ContainerId: args[0], All: *all, Signal: 15}
	if len(args) == 2 {
		kill.Signal, err = c.parseSignal(args[1])
		if err != nil {
			return nil, err
		}
	}
	return &runscpb.Start{Command: &runscpb.Start_Kill{Kill: kill}}, nil
}

func (c *commandLine) parseControl(name string, args []string) (*runscpb.Start, error) {
	usage, count := "runsc [全局选项] "+name+" <容器 ID>", 1
	if name == "list" {
		usage, count = "runsc [全局选项] list", 0
	}
	flags := flag.NewFlagSet("runsc "+name, flag.ContinueOnError)
	args, err := c.parseFlags(flags, args, usage)
	if err != nil {
		return nil, err
	}
	if len(args) != count || (count == 1 && args[0] == "") {
		return nil, fmt.Errorf("runsc %s: 需要 %d 个容器 ID，收到 %q", name, count, args)
	}
	if name == "list" {
		return &runscpb.Start{Command: &runscpb.Start_ListContainers{ListContainers: &runscpb.ListContainers{}}}, nil
	}
	ref := &runscpb.ContainerRef{ContainerId: args[0]}
	start := &runscpb.Start{}
	switch name {
	case "state":
		start.Command = &runscpb.Start_State{State: ref}
	case "delete":
		start.Command = &runscpb.Start_Delete{Delete: ref}
	case "pause":
		start.Command = &runscpb.Start_Pause{Pause: ref}
	case "resume":
		start.Command = &runscpb.Start_Resume{Resume: ref}
	}
	return start, nil
}

func (c *commandLine) parseSignal(value string) (int32, error) {
	if number, err := strconv.Atoi(value); err == nil && number > 0 && number < 65 {
		return int32(number), nil
	}
	name := strings.ToUpper(value)
	if !strings.HasPrefix(name, "SIG") {
		name = "SIG" + name
	}
	// Guest signals use the Linux generic ABI, not the Darwin host numbers.
	linuxNames := [...]string{"", "SIGHUP", "SIGINT", "SIGQUIT", "SIGILL", "SIGTRAP", "SIGABRT",
		"SIGBUS", "SIGFPE", "SIGKILL", "SIGUSR1", "SIGSEGV", "SIGUSR2", "SIGPIPE", "SIGALRM",
		"SIGTERM", "SIGSTKFLT", "SIGCHLD", "SIGCONT", "SIGSTOP", "SIGTSTP", "SIGTTIN", "SIGTTOU",
		"SIGURG", "SIGXCPU", "SIGXFSZ", "SIGVTALRM", "SIGPROF", "SIGWINCH", "SIGIO", "SIGPWR", "SIGSYS"}
	for number, candidate := range linuxNames {
		if candidate == name {
			return int32(number), nil
		}
	}
	return 0, fmt.Errorf("runsc kill: 非法信号 %q", value)
}
