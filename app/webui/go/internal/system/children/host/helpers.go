package host

import (
	"os"
	"path/filepath"
	"strings"
)

var virtualInterfacePrefixes = []string{"lo", "veth", "docker", "br-", "virbr", "cni", "flannel", "cali", "podman", "vxlan", "tun", "tap"}

func isVirtualInterface(name string) bool {
	for _, prefix := range virtualInterfacePrefixes {
		if strings.HasPrefix(name, prefix) {
			return true
		}
	}
	return false
}

func stackedInterfaces(netDir string) map[string]bool {
	stacked := map[string]bool{}
	bonds, _ := os.ReadDir(filepath.Join(netDir, "bonding"))
	for _, bond := range bonds {
		raw, err := os.ReadFile(filepath.Join(netDir, "bonding", bond.Name()))
		if err != nil {
			continue
		}
		for line := range strings.Lines(string(raw)) {
			if member, ok := strings.CutPrefix(line, "Slave Interface:"); ok {
				stacked[strings.TrimSpace(member)] = true
			}
		}
	}
	raw, _ := os.ReadFile(filepath.Join(netDir, "vlan", "config"))
	for line := range strings.Lines(string(raw)) {
		if fields := strings.Split(line, "|"); len(fields) == 3 {
			stacked[strings.TrimSpace(fields[0])] = true
		}
	}
	return stacked
}
