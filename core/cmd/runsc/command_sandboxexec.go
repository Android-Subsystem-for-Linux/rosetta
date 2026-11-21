package main

import (
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"maps"
	"os"
	"path"
	"slices"
	"strings"

	runscpb "github.com/LukeXeon/rosetta/core/api/rosetta/runsc"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"google.golang.org/protobuf/encoding/prototext"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protoreflect"
	sandboxpb "gvisor.dev/gvisor/sandboxexec/proto/sandbox_options_go_proto"
)

func (c *commandLine) parseSandboxExec(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc sandboxexec", flag.ContinueOnError)
	var process specCommand
	process.processFlags(flags, "rootfs")
	name := flags.String("options", "", "Mac 上的 SandboxOptions `文件`，支持 textproto 或二进制 Protobuf")
	args, err := c.parseFlags(flags, args,
		"runsc sandboxexec --rootfs <Android 绝对路径> --options <Mac 文件> [--cwd <guest 目录>] [--] <程序> [参数...]")
	if err != nil {
		return nil, err
	}
	if err := process.setProcess(flags.Name(), args); err != nil {
		return nil, err
	}
	if !path.IsAbs(process.args[0]) {
		return nil, fmt.Errorf("runsc sandboxexec: 程序须为 guest 绝对路径，收到 %q", process.args[0])
	}
	if *name == "" {
		return nil, errors.New("runsc sandboxexec: 需要 --options")
	}
	opts, err := c.readSandboxOptions(*name)
	if err != nil {
		return nil, err
	}
	spec := process.spec()
	if err := c.applySandboxOptions(&spec, opts); err != nil {
		return nil, fmt.Errorf("runsc sandboxexec: %w", err)
	}
	data, err := json.Marshal(spec)
	if err != nil {
		return nil, err
	}
	id, err := token()
	if err != nil {
		return nil, err
	}
	c.retainedID = "sandboxexec-" + id
	return &runscpb.Start{Command: &runscpb.Start_Run{Run: &runscpb.Run{
		Container: &runscpb.ContainerConfig{ContainerId: c.retainedID, SpecJson: string(data)},
		Detach:    true,
	}}}, nil
}

func (c *commandLine) readSandboxOptions(name string) (*sandboxpb.SandboxOptions, error) {
	data, err := os.ReadFile(name)
	if err != nil {
		return nil, fmt.Errorf("runsc sandboxexec: %w", err)
	}
	opts := new(sandboxpb.SandboxOptions)
	if textErr := prototext.Unmarshal(data, opts); textErr != nil {
		if err := proto.Unmarshal(data, opts); err != nil {
			return nil, fmt.Errorf("runsc sandboxexec: 解析 %q: textproto: %v; binary: %w", name, textErr, err)
		}
		if hasUnknownFields(opts.ProtoReflect()) {
			return nil, fmt.Errorf("runsc sandboxexec: %q 包含未知的 Protobuf 字段", name)
		}
	}
	return opts, nil
}

func hasUnknownFields(message protoreflect.Message) bool {
	unknown := len(message.GetUnknown()) != 0
	message.Range(func(field protoreflect.FieldDescriptor, value protoreflect.Value) bool {
		if !unknown && field.Message() != nil {
			if field.IsList() {
				list := value.List()
				for i := 0; i < list.Len() && !unknown; i++ {
					unknown = hasUnknownFields(list.Get(i).Message())
				}
			} else {
				unknown = hasUnknownFields(value.Message())
			}
		}
		return !unknown
	})
	return unknown
}

func (c *commandLine) applySandboxOptions(spec *specs.Spec, opts *sandboxpb.SandboxOptions) error {
	if opts.StdoutFile != "" || opts.StderrFile != "" || opts.DebugOptions != nil || opts.StartTimeoutMs != 0 {
		return errors.New("不支持 stdout_file、stderr_file、debug_options 或 start_timeout_ms")
	}
	if net := opts.NetworkingOptions; net != nil && (net.EnableExternalNetworking ||
		len(net.PortMappings)+len(net.DomainAllowlist)+len(net.DomainDenylist) != 0) {
		return errors.New("仅支持容器默认回环网络，不支持外网、端口映射或域名规则")
	}
	environment := make(map[string]string, len(opts.EnvVars))
	for _, env := range opts.EnvVars {
		name := env.GetName()
		if name == "" || strings.ContainsAny(name, "=\x00") {
			return fmt.Errorf("无效的环境变量名 %q", name)
		}
		switch policy := env.GetPolicyOrValue().(type) {
		case *sandboxpb.EnvVar_Value:
			environment[name] = policy.Value
		case *sandboxpb.EnvVar_Policy:
			switch policy.Policy {
			case sandboxpb.EnvVar_ENV_VAR_POLICY_FORWARD:
				if value, present := os.LookupEnv(name); present {
					environment[name] = value
				}
			case sandboxpb.EnvVar_ENV_VAR_POLICY_UNSET:
				delete(environment, name)
			default:
				return fmt.Errorf("环境变量 %q 的策略 %s 不支持", name, policy.Policy)
			}
		default:
			return fmt.Errorf("环境变量 %q 缺少值或策略", name)
		}
	}
	spec.Process.Env = make([]string, 0, len(environment))
	for _, name := range slices.Sorted(maps.Keys(environment)) {
		spec.Process.Env = append(spec.Process.Env, name+"="+environment[name])
	}
	for _, mount := range opts.Mounts {
		target := path.Clean(mount.GetTarget())
		if !path.IsAbs(target) || target == "/" {
			return fmt.Errorf("无效的挂载目标 %q；根目录用 --rootfs 指定", mount.GetTarget())
		}
		m := specs.Mount{Destination: target}
		switch {
		case mount.GetHostMount() != nil:
			host := mount.GetHostMount()
			if !path.IsAbs(host.HostPath) {
				return fmt.Errorf("bind 源 %q 不是 Android 绝对路径", host.HostPath)
			}
			m.Type, m.Source = "bind", host.HostPath
			if !host.GetOptions().GetPassthrough() {
				m.Options = []string{"ro"}
			}
		case mount.GetSandboxTmpfsMount() != nil:
			m.Type, m.Source = "tmpfs", "tmpfs"
		default:
			return fmt.Errorf("挂载 %q 缺少 host_mount 或 sandbox_tmpfs_mount", target)
		}
		spec.Mounts = append(spec.Mounts, m)
	}
	return nil
}
