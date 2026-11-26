package main

import (
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"math"
	"os"
	"path"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"

	runscpb "github.com/LukeXeon/rosetta/core/api/rosetta/runsc"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/gateway"
)

const commandUsage = `runsc [--device <序列号>] [--network sandbox|none] <命令> [选项] [参数]
runsc --version

命令:
  spec [--bundle <目录>] --rootfs <Android 绝对路径> [--cwd <guest 目录>] [-- 程序 参数...]
  do --root <Android 绝对路径> [--cwd <guest 目录>] [--] <程序> [参数...]
  sandboxexec --rootfs <Android 绝对路径> --options <Mac 文件> [--cwd <guest 目录>] [--] <程序> [参数...]
  bwrap (--bind|--ro-bind) <Android 根目录> / [选项] -- <guest 程序> [参数...]
  run [--bundle <目录>] [--detach] <容器 ID>
  create [--bundle <目录>] <容器 ID>
  start <容器 ID>
  exec [--cwd <guest 目录>] [--env <名称=值>]... <容器 ID> [--] <命令> [参数...]
  port-forward [--stream <Mac Unix socket>] <容器 ID> [本机端口:]guest 端口
  docker-forward <Mac Unix socket>
  checkpoint --image-path <Android 目录> [--leave-running] <容器 ID>
  restore [--bundle <目录>] --image-path <Android 目录> [--detach] <容器 ID>
  statefile [--list | --get <键>] [--key <密钥>] <Mac 镜像文件>
  kill [--all] <容器 ID> [信号]
  state | delete | pause | resume | wait <容器 ID>
  ps [--format table|json] <容器 ID>
  usage [--full] <容器 ID>
  events [--stats] [--interval <秒>] <容器 ID>
  read-control <容器 ID> <控制器> <cgroup 路径> <文件名>
  write-control <容器 ID> <控制器> <cgroup 路径> <文件名> <值>
  update --pids-limit <上限> <容器 ID>
  read [--offset <偏移>] [--size <字节数>] <容器 ID> <guest 绝对路径>
  debug [--stacks] [--ps] [--log-level warning|info|debug] <容器 ID>
  profile <cpu|heap|goroutine|block|mutex|trace> [选项] <容器 ID>
  trace <create|delete|list|metadata|stream> [选项] <容器 ID>
  metric-metadata <容器 ID>
  export-metrics [--exporter-prefix <前缀>] [--sandbox-metrics-filter <正则表达式>] <容器 ID>
  metric-server [--listen <Mac 回环地址:端口>] [--exporter-prefix <前缀>]
  features
  cpu-features [--bitmask] <容器 ID>
  list [--quiet] [--format text|json]
  help platforms
  help syscalls [--format table|csv|json] [--os <系统>] [--arch <架构>] [--filename <Mac 文件>] <容器 ID>
  help [命令]
  flags

全局选项必须放在子命令前，子命令选项必须放在容器 ID 前。
使用 runsc <命令> --help 查看命令帮助。`

type commandLine struct {
	device        string
	output        io.Writer
	stdoutPath    string
	local         func() error
	forward       *portForward
	dockerForward *dockerForward
	metricServer  *metricServer
	retainedID    string
	// network 是全局 --network 的取值，空表示未指定。
	network string
}

func (c *commandLine) parse(args []string) (*runscpb.Start, error) {
	c.local = nil
	c.stdoutPath = ""
	c.forward = nil
	c.dockerForward = nil
	c.metricServer = nil
	c.retainedID = ""
	c.network = ""
	flags := flag.NewFlagSet("runsc", flag.ContinueOnError)
	flags.Func("device", "adb 设备`序列号`；优先于 ANDROID_SERIAL，缺省由 adb 选择", func(value string) error {
		if value == "" {
			return errors.New("设备序列号不能为空")
		}
		c.device = value
		return nil
	})
	version := flags.Bool("version", false, "显示本机 runsc 的源码版本和 OCI 规范版本")
	flags.Func("network", "新容器的网络：sandbox 经 NAT 网关出网，none 只有回环；缺省按 OCI annotation，没有时为 sandbox", func(value string) error {
		if _, err := gateway.ParseNetwork(value); err != nil {
			return err
		}
		c.network = value
		return nil
	})
	args, err := c.parseFlags(flags, args, commandUsage)
	if err != nil {
		return nil, err
	}
	if *version {
		c.local = c.printVersion
		return nil, nil
	}
	if len(args) == 0 {
		return nil, errors.New("runsc: 缺子命令；使用 runsc --help 查看用法")
	}
	name, args := args[0], args[1:]
	if name == "help" {
		if len(args) > 0 && args[0] == "platforms" {
			return c.parsePlatforms(args[1:])
		}
		if len(args) > 0 && args[0] == "syscalls" {
			return c.parseSyscalls(args[1:])
		}
		if len(args) > 1 {
			return nil, fmt.Errorf("runsc help: 至多指定一个命令，收到 %q", args)
		}
		if len(args) == 0 {
			_, err := c.parseFlags(flags, []string{"--help"}, commandUsage)
			return nil, err
		}
		name, args = args[0], []string{"--help"}
	}
	return c.parseCommand(name, args, flags)
}

func (c *commandLine) parseCommand(name string, args []string, global *flag.FlagSet) (*runscpb.Start, error) {
	switch name {
	case "flags":
		return nil, c.parseFlagsCommand(global, args)
	case "spec":
		command := new(specCommand)
		if err := command.parse(c, args); err != nil {
			return nil, err
		}
		c.local = command.write
		return nil, nil
	case "do":
		return c.parseDo(args)
	case "sandboxexec":
		return c.parseSandboxExec(args)
	case "bwrap":
		return c.parseBwrap(args)
	case "statefile":
		return nil, c.parseStatefile(args)
	case "run":
		return c.parseRun(args)
	case "create":
		return c.parseCreate(args)
	case "checkpoint":
		return c.parseCheckpoint(args)
	case "restore":
		return c.parseRestore(args)
	case "exec":
		return c.parseExec(args)
	case "port-forward":
		return c.parsePortForward(args)
	case "docker-forward":
		return nil, c.parseDockerForward(args)
	case "kill":
		return c.parseKill(args)
	case "ps":
		return c.parsePS(args)
	case "usage":
		return c.parseUsage(args)
	case "events":
		return c.parseEvents(args)
	case "features":
		return c.parseFeatures(args)
	case "cpu-features":
		return c.parseCPUFeatures(args)
	case "update":
		return c.parseUpdate(args)
	case "read":
		return c.parseRead(args)
	case "debug":
		return c.parseDebug(args)
	case "profile":
		return c.parseProfile(args)
	case "trace":
		return c.parseTrace(args)
	case "export-metrics":
		return c.parseMetricExport(args)
	case "metric-server":
		return nil, c.parseMetricServer(args)
	case "read-control", "write-control":
		return c.parseCgroupControl(name, args)
	case "list":
		return c.parseList(args)
	case "start", "state", "delete", "pause", "resume", "wait", "metric-metadata":
		return c.parseControl(name, args)
	default:
		return nil, fmt.Errorf("runsc: 未知子命令 %q", name)
	}
}

func (c *commandLine) parsePlatforms(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc help platforms", flag.ContinueOnError)
	args, err := c.parseFlags(flags, args, "runsc [全局选项] help platforms\n列出 Android 运行时支持的 Sentry 平台。")
	if err != nil {
		return nil, err
	}
	if len(args) != 0 {
		return nil, fmt.Errorf("runsc help platforms: 不接受位置参数，收到 %q", args)
	}
	return &runscpb.Start{Command: &runscpb.Start_ListPlatforms{ListPlatforms: &runscpb.ListPlatforms{}}}, nil
}

func (c *commandLine) parseFlags(flags *flag.FlagSet, args []string, usage string) ([]string, error) {
	flags.SetOutput(io.Discard)
	if err := flags.Parse(args); err != nil {
		if !errors.Is(err, flag.ErrHelp) {
			return nil, fmt.Errorf("%s: %w", flags.Name(), err)
		}
		var options strings.Builder
		flags.SetOutput(&options)
		flags.PrintDefaults()
		if _, writeErr := fmt.Fprintf(c.output, "用法: %s\n%s", usage, options.String()); writeErr != nil {
			return nil, writeErr
		}
		return nil, flag.ErrHelp
	}
	return flags.Args(), nil
}

func (c *commandLine) parseRun(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc run", flag.ContinueOnError)
	bundle := c.bundleFlag(flags)
	detach := flags.Bool("detach", false, "启动后立即返回并保留容器；stdin EOF，输出由 Android 丢弃")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] run [--bundle <目录>] [--detach] <容器 ID>")
	if err != nil {
		return nil, err
	}
	config, err := c.readBundle("run", *bundle, args)
	if err != nil {
		return nil, err
	}
	return &runscpb.Start{Command: &runscpb.Start_Run{Run: &runscpb.Run{
		Container: config, Detach: *detach,
	}}}, nil
}

func (c *commandLine) parseCreate(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc create", flag.ContinueOnError)
	bundle := c.bundleFlag(flags)
	args, err := c.parseFlags(flags, args, "runsc [全局选项] create [--bundle <目录>] <容器 ID>")
	if err != nil {
		return nil, err
	}
	config, err := c.readBundle("create", *bundle, args)
	if err != nil {
		return nil, err
	}
	return &runscpb.Start{Command: &runscpb.Start_Create{Create: config}}, nil
}

func (c *commandLine) parseCheckpoint(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc checkpoint", flag.ContinueOnError)
	image := c.imagePathFlag(flags)
	leaveRunning := flags.Bool("leave-running", false, "保存后容器继续运行；缺省时容器随后退出")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] checkpoint --image-path <Android 目录> [--leave-running] <容器 ID>")
	if err != nil {
		return nil, err
	}
	id, err := c.containerID("checkpoint", args)
	if err != nil {
		return nil, err
	}
	if *image == "" {
		return nil, errors.New("runsc checkpoint: 缺 --image-path")
	}
	return &runscpb.Start{Command: &runscpb.Start_Checkpoint{Checkpoint: &runscpb.Checkpoint{
		ContainerId: id, ImagePath: *image, LeaveRunning: *leaveRunning,
	}}}, nil
}

func (c *commandLine) parseRestore(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc restore", flag.ContinueOnError)
	bundle := c.bundleFlag(flags)
	image := c.imagePathFlag(flags)
	detach := flags.Bool("detach", false, "恢复后立即返回并保留容器；stdin EOF，输出由 Android 丢弃")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] restore [--bundle <目录>] --image-path <Android 目录> [--detach] <容器 ID>")
	if err != nil {
		return nil, err
	}
	if *image == "" {
		return nil, errors.New("runsc restore: 缺 --image-path")
	}
	config, err := c.readBundle("restore", *bundle, args)
	if err != nil {
		return nil, err
	}
	return &runscpb.Start{Command: &runscpb.Start_Restore{Restore: &runscpb.Restore{
		Container: config, ImagePath: *image, Detach: *detach,
	}}}, nil
}

func (c *commandLine) bundleFlag(flags *flag.FlagSet) *string {
	return flags.String("bundle", ".", "Mac 上包含 config.json 的 bundle `目录`")
}

// The image path names an Android directory, like OCI root.path; the CLI does
// not interpret it.
func (c *commandLine) imagePathFlag(flags *flag.FlagSet) *string {
	return flags.String("image-path", "", "Android 上保存 checkpoint 镜像的绝对路径`目录`")
}

// validContainerID is upstream runsc's container ID syntax for new
// containers. IDs with ':' are left to the Docker engine, whose task IDs are
// "<namespace>:<task ID>"; other commands accept them to inspect its
// containers.
var validContainerID = regexp.MustCompile(`^[\w+\.-]+$`)

func (c *commandLine) containerID(name string, args []string) (string, error) {
	if len(args) != 1 || args[0] == "" {
		return "", fmt.Errorf("runsc %s: 需要一个容器 ID，收到 %q", name, args)
	}
	return args[0], nil
}

func (c *commandLine) readBundle(name, bundle string, args []string) (*runscpb.ContainerConfig, error) {
	id, err := c.containerID(name, args)
	if err != nil {
		return nil, err
	}
	if !validContainerID.MatchString(id) {
		return nil, fmt.Errorf("runsc %s: 容器 ID %q 只能由字母、数字和 _+.- 组成", name, id)
	}
	bundlePath, err := filepath.Abs(bundle)
	if err != nil {
		return nil, fmt.Errorf("runsc %s: 解析 bundle 路径 %q: %w", name, bundle, err)
	}
	path := filepath.Join(bundlePath, "config.json")
	spec, err := os.ReadFile(path)
	if err != nil {
		return nil, fmt.Errorf("runsc %s: 读取配置 %q: %w", name, path, err)
	}
	if c.network != "" {
		if spec, err = c.setBundleNetwork(spec); err != nil {
			return nil, fmt.Errorf("runsc %s: %q: %w", name, path, err)
		}
	}
	return &runscpb.ContainerConfig{ContainerId: id, SpecJson: string(spec), BundlePath: &bundlePath}, nil
}

// setBundleNetwork 把 --network 写入 config.json 的 annotations，其余字段
// 原样保留。
func (c *commandLine) setBundleNetwork(spec []byte) ([]byte, error) {
	var document map[string]json.RawMessage
	if err := json.Unmarshal(spec, &document); err != nil {
		return nil, err
	}
	var annotations map[string]string
	if raw, ok := document["annotations"]; ok {
		if err := json.Unmarshal(raw, &annotations); err != nil {
			return nil, fmt.Errorf("annotations: %w", err)
		}
	}
	annotations, err := c.networkAnnotations(annotations)
	if err != nil {
		return nil, err
	}
	if document["annotations"], err = json.Marshal(annotations); err != nil {
		return nil, err
	}
	return json.Marshal(document)
}

// networkAnnotations 返回加入 --network 后的 annotations；与配置中已有的
// 取值不同时报错。
func (c *commandLine) networkAnnotations(annotations map[string]string) (map[string]string, error) {
	if c.network == "" {
		return annotations, nil
	}
	if value, ok := annotations[gateway.NetworkAnnotation]; ok && value != c.network {
		return nil, fmt.Errorf("--network=%s 与 annotation %s=%s 冲突", c.network, gateway.NetworkAnnotation, value)
	}
	if annotations == nil {
		annotations = make(map[string]string, 1)
	}
	annotations[gateway.NetworkAnnotation] = c.network
	return annotations, nil
}

func (c *commandLine) parseKill(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc kill", flag.ContinueOnError)
	all := flags.Bool("all", false, "向容器内全部进程发送信号")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] kill [--all] <容器 ID> [信号，默认 TERM]")
	if err != nil {
		return nil, err
	}
	if len(args) < 1 || len(args) > 2 || args[0] == "" {
		return nil, fmt.Errorf("runsc kill: 需要容器 ID 和可选信号，收到 %q", args)
	}
	kill := &runscpb.Kill{ContainerId: args[0], All: *all, Signal: 15}
	if len(args) == 2 {
		kill.Signal, err = c.parseSignal(args[1])
		if err != nil {
			return nil, err
		}
	}
	return &runscpb.Start{Command: &runscpb.Start_Kill{Kill: kill}}, nil
}

func (c *commandLine) parsePS(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc ps", flag.ContinueOnError)
	format := flags.String("format", "table", "输出格式: table 或 json(PID 数组)")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] ps [--format table|json] <容器 ID>")
	if err != nil {
		return nil, err
	}
	if len(args) != 1 || args[0] == "" {
		return nil, fmt.Errorf("runsc ps: 需要一个容器 ID，收到 %q", args)
	}
	request := &runscpb.Ps{ContainerId: args[0]}
	switch *format {
	case "table":
		request.Format = runscpb.Ps_TABLE
	case "json":
		request.Format = runscpb.Ps_JSON
	default:
		return nil, fmt.Errorf("runsc ps: 不支持的格式 %q", *format)
	}
	return &runscpb.Start{Command: &runscpb.Start_Ps{Ps: request}}, nil
}

func (c *commandLine) parseUsage(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc usage", flag.ContinueOnError)
	full := flags.Bool("full", false, "按类别采集详细的内存用量")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] usage [--full] <容器 ID>")
	if err != nil {
		return nil, err
	}
	id, err := c.containerID("usage", args)
	if err != nil {
		return nil, err
	}
	return &runscpb.Start{Command: &runscpb.Start_MemoryUsage{MemoryUsage: &runscpb.MemoryUsageRequest{
		ContainerId: id, Full: *full,
	}}}, nil
}

func (c *commandLine) parseEvents(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc events", flag.ContinueOnError)
	stats := flags.Bool("stats", false, "采集一次统计后退出")
	interval := flags.Int("interval", 5, "持续输出时的采集间隔，单位秒")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] events [--stats] [--interval <秒>] <容器 ID>")
	if err != nil {
		return nil, err
	}
	id, err := c.containerID("events", args)
	if err != nil {
		return nil, err
	}
	if *interval <= 0 || *interval > math.MaxInt32 {
		return nil, fmt.Errorf("runsc events: 非法采集间隔 %d 秒", *interval)
	}
	return &runscpb.Start{Command: &runscpb.Start_Events{Events: &runscpb.Events{
		ContainerId: id, Stats: *stats, IntervalSeconds: int32(*interval),
	}}}, nil
}

func (c *commandLine) parseCgroupControl(name string, args []string) (*runscpb.Start, error) {
	usage := "runsc [全局选项] " + name + " <容器 ID> <控制器> <cgroup 路径> <文件名>"
	count := 4
	if name == "write-control" {
		usage += " <值>"
		count++
	}
	flags := flag.NewFlagSet("runsc "+name, flag.ContinueOnError)
	args, err := c.parseFlags(flags, args, usage)
	if err != nil {
		return nil, err
	}
	if len(args) != count || args[0] == "" {
		return nil, fmt.Errorf("runsc %s: 需要 %d 个位置参数和非空容器 ID，收到 %q", name, count, args)
	}
	ref := &runscpb.CgroupControlRef{
		ContainerId: args[0], Controller: args[1], Path: args[2], Name: args[3],
	}
	if name == "read-control" {
		return &runscpb.Start{Command: &runscpb.Start_ReadControl{ReadControl: ref}}, nil
	}
	return &runscpb.Start{Command: &runscpb.Start_WriteControl{WriteControl: &runscpb.CgroupControlWrite{
		File: ref, Value: args[4],
	}}}, nil
}

func (c *commandLine) parseFeatures(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc features", flag.ContinueOnError)
	args, err := c.parseFlags(flags, args, "runsc [全局选项] features\n输出 Android 运行时的 OCI 能力 JSON。")
	if err != nil {
		return nil, err
	}
	if len(args) != 0 {
		return nil, fmt.Errorf("runsc features: 不接受位置参数，收到 %q", args)
	}
	return &runscpb.Start{Command: &runscpb.Start_Features{Features: &runscpb.FeaturesRequest{}}}, nil
}

func (c *commandLine) parseUpdate(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc update", flag.ContinueOnError)
	limit := flags.Int64("pids-limit", 0, "guest cgroup v2 子组的进程与线程总数上限（正整数）")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] update --pids-limit <上限> <容器 ID>")
	if err != nil {
		return nil, err
	}
	id, err := c.containerID("update", args)
	if err != nil {
		return nil, err
	}
	if *limit <= 0 {
		return nil, fmt.Errorf("runsc update: --pids-limit 须为正整数，收到 %d", *limit)
	}
	return &runscpb.Start{Command: &runscpb.Start_UpdatePidsLimit{UpdatePidsLimit: &runscpb.UpdatePidsLimit{
		ContainerId: id, Limit: *limit,
	}}}, nil
}

func (c *commandLine) parseControl(name string, args []string) (*runscpb.Start, error) {
	usage := "runsc [全局选项] " + name + " <容器 ID>"
	if name == "start" {
		usage += "\n启动已创建的容器并立即返回；stdin EOF，输出由 Android 丢弃，容器由 delete 删除。"
	}
	flags := flag.NewFlagSet("runsc "+name, flag.ContinueOnError)
	args, err := c.parseFlags(flags, args, usage)
	if err != nil {
		return nil, err
	}
	id, err := c.containerID(name, args)
	if err != nil {
		return nil, err
	}
	ref := &runscpb.ContainerRef{ContainerId: id}
	start := &runscpb.Start{}
	switch name {
	case "start":
		start.Command = &runscpb.Start_StartContainer{StartContainer: ref}
	case "state":
		start.Command = &runscpb.Start_State{State: ref}
	case "delete":
		start.Command = &runscpb.Start_Delete{Delete: ref}
	case "pause":
		start.Command = &runscpb.Start_Pause{Pause: ref}
	case "resume":
		start.Command = &runscpb.Start_Resume{Resume: ref}
	case "wait":
		start.Command = &runscpb.Start_Wait{Wait: ref}
	case "metric-metadata":
		start.Command = &runscpb.Start_MetricMetadata{MetricMetadata: ref}
	}
	return start, nil
}

func (c *commandLine) parseList(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc list", flag.ContinueOnError)
	quiet := flags.Bool("quiet", false, "只输出容器 ID，每行一个")
	format := flags.String("format", "text", "输出格式: text 或 json")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] list [--quiet] [--format text|json]")
	if err != nil {
		return nil, err
	}
	if len(args) != 0 {
		return nil, fmt.Errorf("runsc list: 不接受位置参数，收到 %q", args)
	}
	request := &runscpb.ListContainers{}
	switch *format {
	case "text":
		request.Format = runscpb.ListContainers_TEXT
	case "json":
		request.Format = runscpb.ListContainers_JSON
	default:
		return nil, fmt.Errorf("runsc list: 不支持的格式 %q", *format)
	}
	if *quiet {
		request.Format = runscpb.ListContainers_IDS
	}
	return &runscpb.Start{Command: &runscpb.Start_ListContainers{ListContainers: request}}, nil
}

func (c *commandLine) parseRead(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc read", flag.ContinueOnError)
	offset := flags.Int64("offset", 0, "从文件的此字节偏移开始")
	size := flags.Int64("size", 0, "最多读取的字节数，0 表示读到 EOF")
	args, err := c.parseFlags(flags, args, "runsc [全局选项] read [--offset <偏移>] [--size <字节数>] <容器 ID> <guest 绝对路径>")
	if err != nil {
		return nil, err
	}
	if len(args) != 2 || args[0] == "" || !path.IsAbs(args[1]) {
		return nil, fmt.Errorf("runsc read: 需要容器 ID 和 guest 绝对路径，收到 %q", args)
	}
	if *offset < 0 || *size < 0 {
		return nil, fmt.Errorf("runsc read: 偏移和长度须为非负整数，收到 %d、%d", *offset, *size)
	}
	request := &runscpb.ReadFile{ContainerId: args[0], Path: args[1], Offset: *offset, Size: *size}
	return &runscpb.Start{Command: &runscpb.Start_ReadFile{ReadFile: request}}, nil
}

func (c *commandLine) parseDebug(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc debug", flag.ContinueOnError)
	request := &runscpb.Debug{}
	flags.BoolVar(&request.Stacks, "stacks", false, "输出 Sentry 的 Go goroutine 栈")
	flags.BoolVar(&request.Ps, "ps", false, "输出 guest 进程表")
	flags.Func("log-level", "设置 Sentry 日志级别，warning (0)、info (1) 或 debug (2)", func(value string) error {
		var level int32
		switch strings.ToLower(value) {
		case "warning", "0":
			level = 0
		case "info", "1":
			level = 1
		case "debug", "2":
			level = 2
		default:
			return fmt.Errorf("不支持的日志级别 %q", value)
		}
		request.LogLevel = &level
		return nil
	})
	args, err := c.parseFlags(flags, args, "runsc [全局选项] debug [--stacks] [--ps] [--log-level warning|info|debug] <容器 ID>")
	if err != nil {
		return nil, err
	}
	id, err := c.containerID("debug", args)
	if err != nil {
		return nil, err
	}
	if !request.Stacks && !request.Ps && request.LogLevel == nil {
		return nil, errors.New("runsc debug: 请指定 --stacks、--ps 或 --log-level")
	}
	request.ContainerId = id
	return &runscpb.Start{Command: &runscpb.Start_Debug{Debug: request}}, nil
}

func (c *commandLine) parseSignal(value string) (int32, error) {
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
	return 0, fmt.Errorf("runsc kill: 非法信号 %q", value)
}
