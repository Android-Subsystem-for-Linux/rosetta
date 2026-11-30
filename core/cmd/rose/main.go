// Command rose runs the host tools of one Android device: the container runtime
// and the Docker API forward.
package main

import (
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/cmd/internal/docker"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/cmd/internal/runsc"
)

const usage = `rose [--device <序列号>] <命令> [选项] [参数]

命令:
  runsc   在设备上运行容器
  docker  把设备的 Docker Engine 转发到本机

全局选项必须放在命令前。--device 缺省取 ANDROID_SERIAL，都没有时由 adb 选择唯一设备。
使用 rose <命令> --help 查看命令帮助。`

func main() { os.Exit(run(os.Args[1:])) }

func run(args []string) int {
	command := rootCommand{device: os.Getenv("ANDROID_SERIAL")}
	if err := command.parse(args); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			return 0
		}
		fmt.Fprintln(os.Stderr, err)
		return 2
	}
	return command.run(command.args, command.device)
}

type rootCommand struct {
	device string
	args   []string
	run    func(args []string, serial string) int
}

// parse reads the global options, then leaves the rest of argv to the command.
// Scanning stops at the first non-option word, so guest arguments stay untouched.
func (c *rootCommand) parse(args []string) error {
	flags := flag.NewFlagSet("rose", flag.ContinueOnError)
	flags.SetOutput(io.Discard)
	flags.Func("device", "adb 设备`序列号`；优先于 ANDROID_SERIAL，缺省由 adb 选择", func(value string) error {
		if value == "" {
			return errors.New("设备序列号不能为空")
		}
		c.device = value
		return nil
	})
	if err := flags.Parse(args); err != nil {
		if !errors.Is(err, flag.ErrHelp) {
			return fmt.Errorf("rose: %w", err)
		}
		var options strings.Builder
		flags.SetOutput(&options)
		flags.PrintDefaults()
		_, err := fmt.Fprintf(os.Stdout, "用法: %s\n%s", usage, options.String())
		if err != nil {
			return err
		}
		return flag.ErrHelp
	}
	rest := flags.Args()
	if len(rest) == 0 {
		return errors.New("rose: 缺命令；使用 rose --help 查看用法")
	}
	switch rest[0] {
	case "runsc":
		c.run = runsc.Run
	case "docker":
		c.run = docker.Run
	default:
		return fmt.Errorf("rose: 未知命令 %q", rest[0])
	}
	c.args = rest[1:]
	return nil
}
