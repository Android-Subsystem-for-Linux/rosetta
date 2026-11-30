package runsc

import (
	"errors"
	"flag"
	"fmt"
	"io"
	"maps"
	"os"
	"slices"
	"strings"

	"gvisor.dev/gvisor/pkg/state/statefile"
)

type statefileCommand struct {
	path, key, get string
}

func (c *commandLine) parseStatefile(args []string) error {
	flags := flag.NewFlagSet("runsc statefile", flag.ContinueOnError)
	var command statefileCommand
	list := flags.Bool("list", false, "列出镜像头中的元数据键（默认行为）")
	flags.StringVar(&command.get, "get", "", "读取镜像头中的一个元数据`键`")
	flags.StringVar(&command.key, "key", "", "镜像完整性校验`密钥`")
	args, err := c.parseFlags(flags, args,
		"runsc statefile [--list | --get <键>] [--key <密钥>] <Mac 镜像文件>")
	if err != nil {
		return err
	}
	if len(args) != 1 || args[0] == "" {
		return fmt.Errorf("runsc statefile: 需要一个 Mac 镜像文件，收到 %q", args)
	}
	if *list && command.get != "" {
		return errors.New("runsc statefile: --list 与 --get 只能指定一项")
	}
	command.path = args[0]
	c.local = func() error {
		if err := command.inspect(c.output); err != nil {
			return fmt.Errorf("runsc statefile %q: %w", command.path, err)
		}
		return nil
	}
	return nil
}

func (s *statefileCommand) inspect(out io.Writer) error {
	file, err := os.Open(s.path)
	if err != nil {
		return err
	}
	defer func() { _ = file.Close() }()
	metadata, err := statefile.Metadata(file, []byte(s.key))
	if err != nil {
		return err
	}
	if s.get != "" {
		value, ok := metadata[s.get]
		if !ok {
			return fmt.Errorf("镜像没有元数据键 %q", s.get)
		}
		_, err := fmt.Fprintln(out, value)
		return err
	}
	keys := slices.Sorted(maps.Keys(metadata))
	if len(keys) == 0 {
		return nil
	}
	_, err = fmt.Fprintln(out, strings.Join(keys, "\n"))
	return err
}
