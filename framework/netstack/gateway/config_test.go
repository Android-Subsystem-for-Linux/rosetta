package gateway

import (
	"net/netip"
	"reflect"
	"testing"
)

func TestParseNetwork(t *testing.T) {
	cases := map[string]NetworkMode{
		"sandbox": NetworkSandbox,
		"none":    NetworkNone,
		"host":    NetworkHost,
	}
	for input, want := range cases {
		got, err := ParseNetwork(input)
		if err != nil || got != want {
			t.Fatalf("ParseNetwork(%q) = (%v, %v), want (%v, nil)", input, got, err, want)
		}
	}
	for _, bad := range []string{"", "bridge", "HOST"} {
		if got, err := ParseNetwork(bad); err == nil {
			t.Fatalf("ParseNetwork(%q) accepted: %v", bad, got)
		}
	}
}

func TestParsePorts(t *testing.T) {
	ports, err := ParsePorts("8080:80, 0.0.0.0:5353:53/udp,[::1]:8443:443/tcp")
	want := []Port{
		{Protocol: "tcp", Host: netip.MustParseAddrPort("127.0.0.1:8080"), Guest: 80},
		{Protocol: "udp", Host: netip.MustParseAddrPort("0.0.0.0:5353"), Guest: 53},
		{Protocol: "tcp", Host: netip.MustParseAddrPort("[::1]:8443"), Guest: 443},
	}
	if err != nil || !reflect.DeepEqual(ports, want) {
		t.Fatalf("ports=%v error=%v", ports, err)
	}
	for _, port := range want {
		if parsed, err := ParsePorts(port.String()); err != nil || parsed[0] != port {
			t.Fatalf("%v round trip: %v %v", port, parsed, err)
		}
	}
	for _, invalid := range []string{"", "80", "8080:0", "0:80", "8080:80/sctp", "host:8080:80", "8080:70000"} {
		if ports, err := ParsePorts(invalid); err == nil {
			t.Fatalf("accepted %q: %v", invalid, ports)
		}
	}
}

func TestParseNetworkBind(t *testing.T) {
	valid := []string{
		"wifi", "cellular", "ethernet", "vpn", "bluetooth", "usb",
		"iface:wlan0", "iface:rmnet_data0", "iface:v4-rmnet_data0", "iface:tun0", "iface:a23456789012345",
	}
	for _, value := range valid {
		got, err := ParseNetworkBind(value)
		if err != nil || got != value {
			t.Fatalf("ParseNetworkBind(%q) = (%q, %v), want (%q, nil)", value, got, err, value)
		}
	}
	invalid := []string{
		"", "WIFI", "cell", "default", "iface:", "iface:.", "iface:..",
		"iface:wlan 0", "iface:wlan/0", "iface:wlan:0", "iface:wlan\x00",
		"iface:1234567890123456", // 16 bytes exceeds IFNAMSIZ-1
	}
	for _, value := range invalid {
		if got, err := ParseNetworkBind(value); err == nil {
			t.Fatalf("ParseNetworkBind(%q) accepted: %q", value, got)
		}
	}
}
