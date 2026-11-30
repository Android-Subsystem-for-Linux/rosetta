package runsc

import (
	"flag"
	"fmt"
	"runtime/debug"
	"strings"

	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func (c *commandLine) printVersion() error {
	version := "(devel)"
	if info, ok := debug.ReadBuildInfo(); ok {
		if info.Main.Version != "" {
			version = info.Main.Version
		}
		var revision string
		var modified bool
		for _, setting := range info.Settings {
			switch setting.Key {
			case "vcs.revision":
				revision = setting.Value
			case "vcs.modified":
				modified = setting.Value == "true"
			}
		}
		if revision != "" {
			version = revision
			if modified {
				version += "-dirty"
			}
		}
	}
	_, err := fmt.Fprintf(c.output, "runsc version rosetta %s\nspec: %s\n", version, specs.Version)
	return err
}

func (c *commandLine) parseFlagsCommand(global *flag.FlagSet, args []string) error {
	flags := flag.NewFlagSet("runsc flags", flag.ContinueOnError)
	args, err := c.parseFlags(flags, args, "runsc flags\n列出本机 runsc 的全局选项。")
	if err != nil {
		return err
	}
	if len(args) != 0 {
		return fmt.Errorf("runsc flags: 不接受位置参数，收到 %q", args)
	}
	c.local = func() error {
		var description strings.Builder
		global.SetOutput(&description)
		global.PrintDefaults()
		_, err := fmt.Fprint(c.output, description.String())
		return err
	}
	return nil
}
