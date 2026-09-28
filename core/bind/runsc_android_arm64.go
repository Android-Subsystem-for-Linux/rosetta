//go:build android && arm64

package bind

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/LukeXeon/rosetta/core/pkg/control/gateway"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
)

type commandFlag bool // true 表示必须提供值。

func parseFlags(args []string, table map[string]commandFlag) (map[string][]string, []string, error) {
	values := make(map[string][]string)
	index := 0
	for index < len(args) {
		arg := args[index]
		if arg == "--" {
			index++
			break
		}
		if !strings.HasPrefix(arg, "-") || arg == "-" {
			break
		}
		name, value, hasValue := strings.Cut(strings.TrimLeft(arg, "-"), "=")
		needsValue, ok := table[name]
		if !ok {
			return nil, nil, fmt.Errorf("未知选项 -%s", name)
		}
		if bool(needsValue) {
			if !hasValue {
				index++
				if index >= len(args) {
					return nil, nil, fmt.Errorf("选项 -%s 缺少值", name)
				}
				value = args[index]
			}
		} else {
			if hasValue && value != "true" && value != "false" {
				return nil, nil, fmt.Errorf("布尔选项 -%s 的值非法", name)
			}
			if !hasValue {
				value = "true"
			}
		}
		values[name] = append(values[name], value)
		index++
	}
	return values, args[index:], nil
}

func flagValue(flags map[string][]string, name string) string {
	values := flags[name]
	if len(values) == 0 {
		return ""
	}
	return values[len(values)-1]
}

func flagBool(flags map[string][]string, name string) bool { return flagValue(flags, name) == "true" }

var globalOptions = map[string]commandFlag{
	"root": true, "debug": false, "log": true, "log-format": true,
	"debug-log": true, "debug-log-format": true, "platform": true,
	"network": true, "watchdog-action": true, "host-settings": true,
	"file-access": true, "panic-signal": true, "iouring": true,
	"overlay2": true, "directfs": true, "mount-cgroup-v2": true,
	"kvm-use-cpu-nums": true, "TESTONLY-unsafe-nonroot": true,
	"allow-suid": false, "allow-packet-socket-write": true,
	"net-raw": false, "gvisor-gro": false, "log-packets": true,
	"strace": false, "coverage-report": true, "ref-leak-mode": true,
	"pod-init-config": true, "host-uds": true, "host-fifo": true,
	"TESTONLY-nftables": true, "traceback": true,
	"alsologtostderr": false, "systemd-cgroup": true,
}

func writeFD(fd int64, value string) {
	if fd < 0 {
		return
	}
	data := []byte(value)
	for len(data) != 0 {
		n, err := unix.Write(int(fd), data)
		if err != nil || n <= 0 {
			return
		}
		data = data[n:]
	}
}

func readBundle(path string) (string, error) {
	if path == "" {
		path = "."
	}
	bundle, err := filepath.Abs(path)
	if err != nil {
		return "", err
	}
	data, err := os.ReadFile(filepath.Join(bundle, "config.json"))
	if err != nil {
		return "", err
	}
	var spec specs.Spec
	if err := json.Unmarshal(data, &spec); err != nil {
		return "", err
	}
	if spec.Process == nil || len(spec.Process.Args) == 0 || spec.Root == nil || spec.Root.Path == "" {
		return "", fmt.Errorf("OCI config.json 缺少启动命令或根目录")
	}
	if spec.Process.Terminal {
		return "", fmt.Errorf("终端模式尚未接入")
	}
	if !filepath.IsAbs(spec.Root.Path) {
		spec.Root.Path = filepath.Join(bundle, spec.Root.Path)
	}
	if spec.Process.Cwd == "" {
		spec.Process.Cwd = "/"
	}
	for index := range spec.Mounts {
		mount := &spec.Mounts[index]
		if mount.Type == "bind" && !filepath.IsAbs(mount.Source) {
			mount.Source = filepath.Join(bundle, mount.Source)
		}
	}
	normalized, err := json.Marshal(spec)
	return string(normalized), err
}

func signalNumber(value string) (int32, error) {
	if number, err := strconv.Atoi(value); err == nil && number > 0 && number < 65 {
		return int32(number), nil
	}
	name := strings.TrimPrefix(strings.ToUpper(value), "SIG")
	signals := map[string]int32{
		"HUP": 1, "INT": 2, "QUIT": 3, "ILL": 4, "TRAP": 5, "ABRT": 6,
		"BUS": 7, "FPE": 8, "KILL": 9, "USR1": 10, "SEGV": 11, "USR2": 12,
		"PIPE": 13, "ALRM": 14, "TERM": 15, "CHLD": 17, "CONT": 18,
		"STOP": 19, "TSTP": 20, "USR": 10, "SYS": 31,
	}
	if number, ok := signals[name]; ok {
		return number, nil
	}
	return 0, fmt.Errorf("未知信号 %q", value)
}

func (g *Gateway) Runsc(argv0 string, stdin, stdout, stderr int64) int64 {
	streams, err := gateway.TakeStdio(int(stdin), int(stdout), int(stderr))
	if err != nil {
		writeFD(stderr, "runsc: stdio: "+err.Error()+"\n")
		return 1
	}
	defer streams.Close()
	args := strings.Split(argv0, "\x00")
	if len(args) != 0 && (args[0] == "runsc" || strings.HasSuffix(args[0], "/runsc")) {
		args = args[1:]
	}
	globals, rest, err := parseFlags(args, globalOptions)
	if err != nil {
		writeFD(stderr, "runsc: "+err.Error()+"\n")
		return 2
	}
	if flagValue(globals, "platform") != "" && flagValue(globals, "platform") != "rosetta" {
		writeFD(stderr, "runsc: 平台只能是 rosetta\n")
		return 2
	}
	if len(rest) == 0 {
		writeFD(stderr, "runsc: 缺少命令\n")
		return 2
	}
	command, values := rest[0], rest[1:]
	result, err := g.runscCommand(command, values, streams, stdout)
	if err != nil {
		writeFD(stderr, "runsc "+command+": "+err.Error()+"\n")
		if result == 0 {
			return 1
		}
	}
	return result
}

func (g *Gateway) runscCommand(command string, args []string, streams *gateway.Stdio, stdout int64) (int64, error) {
	switch command {
	case "create", "run":
		flags, rest, err := parseFlags(args, map[string]commandFlag{
			"bundle": true, "pid-file": true, "detach": false,
			"user-log": true, "console-socket": true,
		})
		if err != nil {
			return 2, err
		}
		if len(rest) != 1 {
			return 2, fmt.Errorf("需要一个容器 ID")
		}
		if flagValue(flags, "console-socket") != "" {
			return 2, fmt.Errorf("终端模式尚未接入")
		}
		spec, err := readBundle(flagValue(flags, "bundle"))
		if err != nil {
			return 1, err
		}
		ctx, cancel := context.WithTimeout(context.Background(), 360*time.Second)
		pid, err := g.client.Create(ctx, rest[0], spec, streams)
		cancel()
		if err != nil {
			return 1, err
		}
		if path := flagValue(flags, "pid-file"); path != "" {
			if err := os.WriteFile(path, []byte(strconv.Itoa(int(pid))), 0644); err != nil {
				return 1, err
			}
		}
		if command == "create" {
			return 0, nil
		}
		start, cancel := context.WithTimeout(context.Background(), 120*time.Second)
		_, err = g.client.Start(start, rest[0])
		cancel()
		if err != nil {
			return 1, err
		}
		if flagBool(flags, "detach") {
			return 0, nil
		}
		code, err := g.client.Wait(context.Background(), rest[0])
		_ = g.client.Delete(context.Background(), rest[0], true)
		return int64(code), err
	case "start", "wait", "state", "pause", "resume", "delete":
		if len(args) != 1 {
			return 2, fmt.Errorf("需要一个容器 ID")
		}
		id := args[0]
		switch command {
		case "start":
			_, err := g.client.Start(context.Background(), id)
			return 0, err
		case "wait":
			code, err := g.client.Wait(context.Background(), id)
			return int64(code), err
		case "state":
			state, err := g.client.State(context.Background(), id)
			if err == nil {
				writeFD(stdout, state+"\n")
			}
			return 0, err
		case "pause":
			return 0, g.client.Pause(context.Background(), id)
		case "resume":
			return 0, g.client.Resume(context.Background(), id)
		case "delete":
			return 0, g.client.Delete(context.Background(), id, true)
		}
	case "kill":
		flags, rest, err := parseFlags(args, map[string]commandFlag{"all": false})
		if err != nil {
			return 2, err
		}
		if len(rest) < 1 || len(rest) > 2 {
			return 2, fmt.Errorf("用法: kill [-all] <id> [信号]")
		}
		signo := int32(unix.SIGTERM)
		if len(rest) == 2 {
			signo, err = signalNumber(rest[1])
			if err != nil {
				return 2, err
			}
		}
		return 0, g.client.Signal(context.Background(), rest[0], signo, flagBool(flags, "all"))
	case "exec":
		flags, rest, err := parseFlags(args, map[string]commandFlag{
			"process": true, "cwd": true, "env": true,
		})
		if err != nil {
			return 2, err
		}
		if len(rest) < 1 {
			return 2, fmt.Errorf("缺少容器 ID")
		}
		var process specs.Process
		if path := flagValue(flags, "process"); path != "" {
			data, err := os.ReadFile(path)
			if err != nil {
				return 1, err
			}
			if err := json.Unmarshal(data, &process); err != nil {
				return 1, err
			}
		} else {
			if len(rest) < 2 {
				return 2, fmt.Errorf("缺少执行命令")
			}
			process.Args = rest[1:]
		}
		process.Env = append(process.Env, flags["env"]...)
		if cwd := flagValue(flags, "cwd"); cwd != "" {
			process.Cwd = cwd
		}
		data, err := json.Marshal(process)
		if err != nil {
			return 1, err
		}
		code, err := g.client.Exec(context.Background(), rest[0], string(data), streams)
		return int64(code), err
	case "list":
		flags, rest, err := parseFlags(args, map[string]commandFlag{
			"quiet": false, "format": true,
		})
		if err != nil || len(rest) != 0 {
			return 2, fmt.Errorf("list 选项非法")
		}
		list, err := g.client.List(context.Background())
		if err != nil {
			return 1, err
		}
		if flagBool(flags, "quiet") {
			var rows []struct {
				ID string `json:"id"`
			}
			if err := json.Unmarshal([]byte(list), &rows); err != nil {
				return 1, err
			}
			for _, row := range rows {
				writeFD(stdout, row.ID+"\n")
			}
			return 0, nil
		}
		writeFD(stdout, list+"\n")
		return 0, nil
	}
	return 2, fmt.Errorf("未知命令 %q", command)
}
