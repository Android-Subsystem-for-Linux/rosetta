package runsc

import (
	"errors"
	"flag"
	"fmt"
	"os"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	runscpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/runsc"
	"google.golang.org/protobuf/encoding/protojson"
	"google.golang.org/protobuf/types/known/emptypb"
)

func (c *commandLine) parseTrace(args []string) (*runscpb.Start, error) {
	const usage = "runsc [全局选项] trace <create|delete|list|metadata|stream> [选项] <容器 ID>"
	if len(args) == 0 {
		return nil, errors.New("runsc trace: 缺子命令，使用 runsc trace --help")
	}
	op, args := args[0], args[1:]
	if op == "--help" || op == "-h" {
		_, err := c.parseFlags(flag.NewFlagSet("runsc trace", flag.ContinueOnError), []string{op}, usage)
		return nil, err
	}
	flags := flag.NewFlagSet("runsc trace "+op, flag.ContinueOnError)
	request := new(runscpb.Trace)
	switch op {
	case "create":
		config := flags.String("config", "", "Mac 上的 trace 会话 JSON `文件`")
		force := flags.Bool("force", false, "替换同名 trace 会话")
		id, err := c.traceTarget(flags, args, "create --config <Mac 文件> [--force] <容器 ID>")
		if err != nil {
			return nil, err
		}
		session, err := c.readTraceConfig(*config)
		if err != nil {
			return nil, err
		}
		request.ContainerId = id
		request.Operation = &runscpb.Trace_Create{
			Create: &hostedpb.TraceCreateRequest{Session: session, Force: *force},
		}
	case "delete":
		name := flags.String("name", "", "要删除的 trace 会话`名称`")
		id, err := c.traceTarget(flags, args, "delete --name <名称> <容器 ID>")
		if err != nil {
			return nil, err
		}
		if *name == "" {
			return nil, errors.New("runsc trace delete: 需要 --name")
		}
		request.ContainerId, request.Operation = id, &runscpb.Trace_DeleteName{DeleteName: *name}
	case "list", "metadata", "stream":
		id, err := c.traceTarget(flags, args, op+" <容器 ID>")
		if err != nil {
			return nil, err
		}
		request.ContainerId = id
		switch op {
		case "list":
			request.Operation = &runscpb.Trace_List{List: &emptypb.Empty{}}
		case "metadata":
			request.Operation = &runscpb.Trace_Metadata{Metadata: &emptypb.Empty{}}
		case "stream":
			request.Operation = &runscpb.Trace_Stream{Stream: &emptypb.Empty{}}
		}
	default:
		return nil, fmt.Errorf("runsc trace: 未知子命令 %q", op)
	}
	return &runscpb.Start{Command: &runscpb.Start_Trace{Trace: request}}, nil
}

func (c *commandLine) traceTarget(flags *flag.FlagSet, args []string, usage string) (string, error) {
	args, err := c.parseFlags(flags, args, "runsc [全局选项] trace "+usage)
	if err != nil {
		return "", err
	}
	return c.containerID(flags.Name()[len("runsc "):], args)
}

func (c *commandLine) readTraceConfig(name string) (*hostedpb.TraceSessionConfig, error) {
	if name == "" {
		return nil, errors.New("runsc trace create: 需要 --config")
	}
	data, err := os.ReadFile(name)
	if err != nil {
		return nil, fmt.Errorf("runsc trace create: %w", err)
	}
	config := new(hostedpb.TraceSessionConfig)
	if err := protojson.Unmarshal(data, config); err != nil {
		return nil, fmt.Errorf("runsc trace create: 解析 %q: %w", name, err)
	}
	return config, nil
}
