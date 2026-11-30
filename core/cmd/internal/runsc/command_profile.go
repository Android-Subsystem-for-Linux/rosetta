package runsc

import (
	"errors"
	"flag"
	"fmt"
	"strings"
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	runscpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/runsc"
)

func (c *commandLine) parseProfile(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc profile", flag.ContinueOnError)
	args, err := c.parseFlags(flags, args,
		"runsc [全局选项] profile <cpu|heap|goroutine|block|mutex|trace> [选项] <容器 ID>")
	if err != nil {
		return nil, err
	}
	if len(args) == 0 {
		return nil, errors.New("runsc profile: 缺少采集类型")
	}
	name, args := args[0], args[1:]
	value, ok := hostedpb.ProfileRequest_Kind_value[strings.ToUpper(name)]
	if !ok || value == int32(hostedpb.ProfileRequest_KIND_UNSPECIFIED) {
		return nil, fmt.Errorf("runsc profile: 未知采集类型 %q", name)
	}
	kind := hostedpb.ProfileRequest_Kind(value)
	flags = flag.NewFlagSet("runsc profile "+name, flag.ContinueOnError)
	var duration time.Duration
	var timing string
	switch kind {
	case hostedpb.ProfileRequest_HEAP:
		timing = " [--delay <时长>]"
		flags.DurationVar(&duration, "delay", 0, "采集前的等待时长")
	case hostedpb.ProfileRequest_GOROUTINE:
	default:
		timing = " [--duration <时长>]"
		flags.DurationVar(&duration, "duration", 30*time.Second, "采集时长，例如 5s")
	}
	output := flags.String("output", "", "写入 Mac 上的`文件`，默认写 stdout")
	args, err = c.parseFlags(flags, args, flags.Name()+timing+" [--output <文件>] <容器 ID>")
	if err != nil {
		return nil, err
	}
	id, err := c.containerID("profile "+name, args)
	if err != nil {
		return nil, err
	}
	if duration < 0 || (duration == 0 && flags.Lookup("duration") != nil) {
		return nil, fmt.Errorf("runsc profile %s: 非法时长 %v", name, duration)
	}
	c.stdoutPath = *output
	return &runscpb.Start{Command: &runscpb.Start_Profile{Profile: &runscpb.Profile{
		ContainerId: id,
		Request:     &hostedpb.ProfileRequest{Kind: kind, DurationNanos: duration.Nanoseconds()},
	}}}, nil
}
