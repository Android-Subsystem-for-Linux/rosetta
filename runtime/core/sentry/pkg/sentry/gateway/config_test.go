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
