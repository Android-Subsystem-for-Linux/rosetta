package main

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	runscpb "github.com/LukeXeon/rosetta/core/api/rosetta/runsc/v1"
)

var errUsage = errors.New(`用法: runsc [全局旗标] <命令> [参数]
  run [--bundle <目录>] <容器 ID>
  exec <容器 ID> [--] <命令> [参数...]
  kill [--all] <容器 ID> [信号]
  state | delete | pause | resume <容器 ID>
  list`)

var subcommands = map[string]bool{
	"run": true, "exec": true, "kill": true, "state": true, "delete": true,
	"pause": true, "resume": true, "list": true,
}

// parseCommand 把 runsc 命令行解析为交给 App 接入会话的结构化命令。全局旗标
// 与上游 runsc 兼容:只解释 --bundle,其余旗标跳过;没有 "=" 的旗标仅在后一
// 个参数既不是旗标也不是子命令时才带值,布尔旗标因此不会吞掉子命令。
func parseCommand(argv []string) (*runscpb.Start, error) {
	bundle := ""
	index := 1
	for index < len(argv) && strings.HasPrefix(argv[index], "-") {
		if path, last, ok, err := bundleAt(argv, index); err != nil {
			return nil, err
		} else if ok {
			bundle, index = path, last
		} else if !strings.Contains(argv[index], "=") && index+1 < len(argv) &&
			!strings.HasPrefix(argv[index+1], "-") && !subcommands[argv[index+1]] {
			index++
		}
		index++
	}
	if index >= len(argv) {
		return nil, errUsage
	}
	name, args := argv[index], argv[index+1:]
	switch name {
	case "run":
		return parseRun(bundle, args)
	case "exec":
		return parseExec(args)
	case "kill":
		return parseKill(args)
	case "list":
		return &runscpb.Start{Command: &runscpb.Start_ListContainers{ListContainers: &runscpb.ListContainers{}}}, nil
	}
	if len(args) == 0 || args[0] == "" {
		return nil, fmt.Errorf("runsc %s: 缺容器 ID", name)
	}
	ref := &runscpb.ContainerRef{ContainerId: args[0]}
	switch name {
	case "state":
		return &runscpb.Start{Command: &runscpb.Start_State{State: ref}}, nil
	case "delete":
		return &runscpb.Start{Command: &runscpb.Start_Delete{Delete: ref}}, nil
	case "pause":
		return &runscpb.Start{Command: &runscpb.Start_Pause{Pause: ref}}, nil
	case "resume":
		return &runscpb.Start{Command: &runscpb.Start_Resume{Resume: ref}}, nil
	}
	return nil, fmt.Errorf("runsc: 未知子命令 %s", name)
}

// bundleAt 识别 --bundle/-bundle/-b 的两种写法,返回路径与已消耗的最后一个下标。
func bundleAt(argv []string, index int) (path string, last int, ok bool, err error) {
	flag := argv[index]
	for _, name := range []string{"--bundle", "-bundle", "-b"} {
		if value, found := strings.CutPrefix(flag, name+"="); found {
			return value, index, true, nil
		}
		if flag == name {
			if index+1 >= len(argv) {
				return "", 0, false, fmt.Errorf("runsc: %s 缺路径", flag)
			}
			return argv[index+1], index + 1, true, nil
		}
	}
	return "", 0, false, nil
}

// parseRun 读取 bundle 中的 config.json 原文;--bundle 可写在全局位或子命令后。
func parseRun(bundle string, args []string) (*runscpb.Start, error) {
	var rest []string
	for index := 0; index < len(args); index++ {
		if path, last, ok, err := bundleAt(args, index); err != nil {
			return nil, err
		} else if ok {
			bundle, index = path, last
		} else {
			rest = append(rest, args[index])
		}
	}
	if len(rest) == 0 || rest[0] == "" {
		return nil, errors.New("runsc run: 缺容器 ID")
	}
	if bundle == "" {
		return nil, errors.New("runsc run: 缺 --bundle")
	}
	spec, err := os.ReadFile(filepath.Join(bundle, "config.json"))
	if err != nil {
		return nil, fmt.Errorf("runsc run: 读取 bundle: %w", err)
	}
	return &runscpb.Start{Command: &runscpb.Start_Run{Run: &runscpb.Run{
		ContainerId: rest[0], SpecJson: string(spec),
	}}}, nil
}

func parseExec(args []string) (*runscpb.Start, error) {
	if len(args) == 0 || args[0] == "" {
		return nil, errors.New("runsc exec: 缺容器 ID")
	}
	command := args[1:]
	if len(command) > 0 && command[0] == "--" {
		command = command[1:]
	}
	if len(command) == 0 {
		return nil, errors.New("runsc exec: 缺命令")
	}
	return &runscpb.Start{Command: &runscpb.Start_Exec{Exec: &runscpb.Exec{
		ContainerId: args[0], Argv: command,
	}}}, nil
}

// parseKill 接受数字信号或信号名(KILL、SIGKILL),缺省为 SIGTERM。
func parseKill(args []string) (*runscpb.Start, error) {
	kill := &runscpb.Kill{Signal: 15}
	var positional []string
	for _, arg := range args {
		if arg == "--all" {
			kill.All = true
		} else {
			positional = append(positional, arg)
		}
	}
	if len(positional) == 0 || positional[0] == "" {
		return nil, errors.New("runsc kill: 缺容器 ID")
	}
	kill.ContainerId = positional[0]
	if len(positional) > 1 {
		signal, err := parseSignal(positional[1])
		if err != nil {
			return nil, err
		}
		kill.Signal = signal
	}
	return &runscpb.Start{Command: &runscpb.Start_Kill{Kill: kill}}, nil
}

func parseSignal(value string) (int32, error) {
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
	return 0, fmt.Errorf("runsc kill: 非法信号 %s", value)
}
