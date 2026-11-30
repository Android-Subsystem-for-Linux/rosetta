package runsc

import (
	"flag"

	runscpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/runsc"
)

func (c *commandLine) parseDo(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc do", flag.ContinueOnError)
	var config specCommand
	config.processFlags(flags, "root")
	args, err := c.parseFlags(flags, args,
		"runsc [全局选项] do --root <Android 绝对路径> [--cwd <guest 目录>] [--] <程序> [参数...]")
	if err != nil {
		return nil, err
	}
	if err := config.setProcess(flags.Name(), args); err != nil {
		return nil, err
	}
	return c.runSpec("do", config.spec(), false)
}
