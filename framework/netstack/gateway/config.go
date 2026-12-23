// Package gateway 把容器的 eth0 经 Sentry 进程内的用户态 NAT 接到 Android：
// guest 的 TCP、UDP 与 ICMP echo 由 App UID 的普通 socket 发出，DNS 查询交给
// Android 解析器，发布的端口把 Android 上的连接转给 guest 服务。
//
// 本文件只有 OCI annotation 的取值契约，Mac 上的 runsc 与 Sentry 共用。
package gateway

import (
	"fmt"
	"net/netip"
	"strconv"
	"strings"
	"unicode"
)

const (
	// NetworkAnnotation 选择初始网络命名空间：sandbox 增加经网关出网的
	// eth0，none 只保留 lo，host 直通 Android 宿主内核网络栈。缺省为 sandbox。
	NetworkAnnotation = "dev.gvisor.flag.network"
	// PortsAnnotation 是逗号分隔的发布端口列表，格式见 ParsePorts。
	PortsAnnotation = "dev.asl.network.ports"
	// NetworkBindAnnotation 将容器出站流量与 DNS 绑定到指定 Android 网络，
	// 取值为传输类型（wifi/cellular/ethernet/vpn/bluetooth/usb）或 iface:<接口名>。
	NetworkBindAnnotation = "dev.asl.network.bind"
)

// NetworkMode 表示初始网络命名空间的运行模式。
type NetworkMode int

const (
	// NetworkNone 只保留 loopback，不自动接入外部网络（零值安全默认）。
	NetworkNone NetworkMode = iota
	// NetworkSandbox 为初始网络命名空间增加经 Sentry 用户态 NAT 网关出网的 eth0。
	NetworkSandbox
	// NetworkHost 使用 gVisor hostinet 直通 Android 宿主内核网络栈。
	NetworkHost
)

// ParseNetwork 解析 NetworkAnnotation 的取值。
func ParseNetwork(value string) (NetworkMode, error) {
	switch value {
	case "sandbox":
		return NetworkSandbox, nil
	case "none":
		return NetworkNone, nil
	case "host":
		return NetworkHost, nil
	}
	return NetworkNone, fmt.Errorf("未知的网络模式 %q，可用 sandbox、none 或 host", value)
}

// Port 把 guest eth0 上的端口发布到 Android 地址。
type Port struct {
	Protocol string         // tcp 或 udp
	Host     netip.AddrPort // Android 上的监听地址
	Guest    uint16
}

// ParsePorts 解析 [IP:]宿主端口:guest端口[/tcp|/udp] 的逗号分隔列表。
// IP 缺省为 127.0.0.1，协议缺省为 tcp；IPv6 地址写在方括号内。
func ParsePorts(value string) ([]Port, error) {
	var ports []Port
	for item := range strings.SplitSeq(value, ",") {
		port, err := parsePort(strings.TrimSpace(item))
		if err != nil {
			return nil, fmt.Errorf("发布端口 %q: %w", item, err)
		}
		ports = append(ports, port)
	}
	return ports, nil
}

func parsePort(item string) (Port, error) {
	mapping, protocol, ok := strings.Cut(item, "/")
	if !ok {
		protocol = "tcp"
	}
	if protocol != "tcp" && protocol != "udp" {
		return Port{}, fmt.Errorf("协议 %q 不是 tcp 或 udp", protocol)
	}
	split := strings.LastIndexByte(mapping, ':')
	if split < 0 {
		return Port{}, fmt.Errorf("缺少 guest 端口")
	}
	guest, err := parsePortNumber(mapping[split+1:])
	if err != nil {
		return Port{}, err
	}
	host := netip.AddrPortFrom(netip.AddrFrom4([4]byte{127, 0, 0, 1}), 0)
	if hostPart := mapping[:split]; strings.ContainsRune(hostPart, ':') {
		if host, err = netip.ParseAddrPort(hostPart); err != nil {
			return Port{}, err
		}
		if host.Port() == 0 {
			return Port{}, fmt.Errorf("宿主端口不能为 0")
		}
	} else {
		number, err := parsePortNumber(hostPart)
		if err != nil {
			return Port{}, err
		}
		host = netip.AddrPortFrom(host.Addr(), number)
	}
	return Port{Protocol: protocol, Host: host, Guest: guest}, nil
}

func parsePortNumber(value string) (uint16, error) {
	number, err := strconv.ParseUint(value, 10, 16)
	if err != nil || number == 0 {
		return 0, fmt.Errorf("端口 %q 不是 1 到 65535 的整数", value)
	}
	return uint16(number), nil
}

// String 返回 ParsePorts 接受的写法。
func (p Port) String() string {
	return fmt.Sprintf("%s:%d/%s", p.Host, p.Guest, p.Protocol)
}

// ParseNetworkBind 校验 NetworkBindAnnotation 的取值，规范返回原值。
// 接受传输类型（wifi/cellular/ethernet/vpn/bluetooth/usb）或 iface:<Linux 接口名>。
func ParseNetworkBind(value string) (string, error) {
	switch value {
	case "wifi", "cellular", "ethernet", "vpn", "bluetooth", "usb":
		return value, nil
	}
	if iface, ok := strings.CutPrefix(value, "iface:"); ok {
		if !isValidNetDevName(iface) {
			return "", fmt.Errorf("非法的网络接口名 %q，长度须为 1..15 字节且不含空白、'/' 或 ':'", iface)
		}
		return value, nil
	}
	return "", fmt.Errorf("未知的网络绑定目标 %q，可用 wifi、cellular、ethernet、vpn、bluetooth、usb 或 iface:<接口名>", value)
}

func isValidNetDevName(name string) bool {
	if len(name) == 0 || len(name) > 15 || name == "." || name == ".." {
		return false
	}
	for i := range len(name) {
		b := name[i]
		if b <= 0x20 || b == 0x7f || b == '/' || b == ':' {
			return false
		}
	}
	for _, r := range name {
		if unicode.IsSpace(r) {
			return false
		}
	}
	return true
}
