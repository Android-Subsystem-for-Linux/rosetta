package main

import (
	"encoding/json"
	"flag"
	"fmt"

	runscpb "github.com/LukeXeon/rosetta/core/api/rosetta/runsc"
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
	data, err := json.Marshal(config.spec())
	if err != nil {
		return nil, fmt.Errorf("runsc do: 编码配置: %w", err)
	}
	id, err := token()
	if err != nil {
		return nil, fmt.Errorf("runsc do: 生成容器 ID: %w", err)
	}
	return &runscpb.Start{Command: &runscpb.Start_Run{Run: &runscpb.Run{
		Container: &runscpb.ContainerConfig{ContainerId: "do-" + id, SpecJson: string(data)},
	}}}, nil
}
