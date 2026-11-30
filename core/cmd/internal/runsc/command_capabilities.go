package runsc

import (
	"flag"
	"fmt"
	"strings"

	runscpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/runsc"
)

func (c *commandLine) parseCPUFeatures(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc cpu-features", flag.ContinueOnError)
	bitmask := flags.Bool("bitmask", false, "输出逗号分隔的十六进制 uint32 位图")
	args, err := c.parseFlags(flags, args, "runsc cpu-features [--bitmask] <容器 ID>")
	if err != nil {
		return nil, err
	}
	id, err := c.containerID("cpu-features", args)
	if err != nil {
		return nil, err
	}
	return &runscpb.Start{Command: &runscpb.Start_CpuFeatures{CpuFeatures: &runscpb.CpuFeaturesRequest{
		ContainerId: id, Bitmask: *bitmask,
	}}}, nil
}

func (c *commandLine) parseSyscalls(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc help syscalls", flag.ContinueOnError)
	osName := flags.String("os", "all", "筛选操作系统，例如 linux")
	arch := flags.String("arch", "all", "筛选架构，例如 arm64")
	format := flags.String("format", "table", "输出格式：table、csv 或 json")
	filename := flags.String("filename", "", "写入 Mac 上的`文件`，默认写 stdout")
	args, err := c.parseFlags(flags, args,
		"runsc help syscalls [--format table|csv|json] [--os <系统>] [--arch <架构>] [--filename <Mac 文件>] <容器 ID>")
	if err != nil {
		return nil, err
	}
	id, err := c.containerID("help syscalls", args)
	if err != nil {
		return nil, err
	}
	value, ok := runscpb.SyscallsRequest_Format_value[strings.ToUpper(*format)]
	if !ok || value == int32(runscpb.SyscallsRequest_FORMAT_UNSPECIFIED) {
		return nil, fmt.Errorf("runsc help syscalls: 不支持的格式 %q", *format)
	}
	c.stdoutPath = *filename
	return &runscpb.Start{Command: &runscpb.Start_Syscalls{Syscalls: &runscpb.SyscallsRequest{
		ContainerId: id, Os: *osName, Arch: *arch, Format: runscpb.SyscallsRequest_Format(value),
	}}}, nil
}
