//go:build linux || android

package ifaddrs

import (
	"net/netip"
	"testing"

	"golang.org/x/sys/unix"
)

func TestListIncludesLoopback(t *testing.T) {
	ifs, err := List()
	if err != nil {
		t.Fatalf("List: %v", err)
	}
	wantLoopback := netip.MustParsePrefix("127.0.0.1/8")
	for _, iface := range ifs {
		if iface.Flags&unix.IFF_LOOPBACK == 0 {
			continue
		}
		if iface.Index <= 0 || iface.Name == "" {
			t.Fatalf("invalid loopback interface: %+v", iface)
		}
		for _, pfx := range iface.Addrs {
			if pfx == wantLoopback {
				return
			}
		}
	}
	t.Fatalf("loopback %s not found in %+v", wantLoopback, ifs)
}
