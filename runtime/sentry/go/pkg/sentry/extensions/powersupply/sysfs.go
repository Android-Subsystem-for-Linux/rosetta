//go:build linux || android

package powersupply

import (
	"bytes"
	"cmp"
	"slices"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
)

// PopulateSysfs installs live DynamicDirProvider trees at
// /sys/devices/virtual/power_supply and /sys/class/power_supply. The same
// method is reused for both initial mount and sys.WithRestoreCustomSysfs.
func (h *Hub) PopulateSysfs(custom *sys.CustomSysfs) {
	virtual := hostdev.EnsureVirtualSysfsDir(custom, "virtual")
	virtual.Dirs["power_supply"] = &sys.CustomDir{
		DynamicProvider: &devicesDirProvider{hub: h},
	}
	custom.Class["power_supply"] = &sys.CustomDir{
		DynamicProvider: &classDirProvider{hub: h},
	}
}

func sortDynamicEntries(entries []sys.DynamicEntry) []sys.DynamicEntry {
	slices.SortFunc(entries, func(a, b sys.DynamicEntry) int {
		return cmp.Compare(a.Name, b.Name)
	})
	return entries
}

// devicesDirProvider serves /sys/devices/virtual/power_supply/<name>/.
type devicesDirProvider struct {
	hub *Hub
}

func (p *devicesDirProvider) EntryValid(name string, gen uint64) bool {
	p.hub.mu.RLock()
	node, ok := p.hub.nodes[name]
	valid := ok && node.gen == gen
	p.hub.mu.RUnlock()
	return valid
}

func (p *devicesDirProvider) Lookup(_ context.Context, name string) (sys.DynamicEntry, bool) {
	p.hub.mu.RLock()
	node, ok := p.hub.nodes[name]
	var gen uint64
	if ok {
		gen = node.gen
	}
	p.hub.mu.RUnlock()
	if !ok {
		return sys.DynamicEntry{}, false
	}
	return sys.DynamicEntry{
		Name: name,
		Kind: sys.DynamicEntryDir,
		Gen:  gen,
		Dir:  &supplyDirProvider{hub: p.hub, name: name, nodeGen: gen},
	}, true
}

func (p *devicesDirProvider) List(_ context.Context) []sys.DynamicEntry {
	p.hub.mu.RLock()
	out := make([]sys.DynamicEntry, 0, len(p.hub.nodes))
	for _, node := range p.hub.nodes {
		out = append(out, sys.DynamicEntry{
			Name: node.name,
			Kind: sys.DynamicEntryDir,
			Gen:  node.gen,
			Dir:  &supplyDirProvider{hub: p.hub, name: node.name, nodeGen: node.gen},
		})
	}
	p.hub.mu.RUnlock()
	return sortDynamicEntries(out)
}

// classDirProvider serves /sys/class/power_supply/<name> symlinks.
type classDirProvider struct {
	hub *Hub
}

func (p *classDirProvider) EntryValid(name string, gen uint64) bool {
	p.hub.mu.RLock()
	node, ok := p.hub.nodes[name]
	valid := ok && node.gen == gen
	p.hub.mu.RUnlock()
	return valid
}

func (p *classDirProvider) Lookup(_ context.Context, name string) (sys.DynamicEntry, bool) {
	p.hub.mu.RLock()
	node, ok := p.hub.nodes[name]
	var gen uint64
	if ok {
		gen = node.gen
	}
	p.hub.mu.RUnlock()
	if !ok {
		return sys.DynamicEntry{}, false
	}
	return sys.DynamicEntry{
		Name:   name,
		Kind:   sys.DynamicEntrySymlink,
		Gen:    gen,
		Target: "../../devices/virtual/power_supply/" + name,
	}, true
}

func (p *classDirProvider) List(_ context.Context) []sys.DynamicEntry {
	p.hub.mu.RLock()
	out := make([]sys.DynamicEntry, 0, len(p.hub.nodes))
	for _, node := range p.hub.nodes {
		out = append(out, sys.DynamicEntry{
			Name:   node.name,
			Kind:   sys.DynamicEntrySymlink,
			Gen:    node.gen,
			Target: "../../devices/virtual/power_supply/" + node.name,
		})
	}
	p.hub.mu.RUnlock()
	return sortDynamicEntries(out)
}

// supplyDirProvider serves attributes under /sys/devices/virtual/power_supply/<name>/.
type supplyDirProvider struct {
	hub     *Hub
	name    string
	nodeGen uint64
}

func (p *supplyDirProvider) EntryValid(attrName string, gen uint64) bool {
	if gen != p.nodeGen {
		return false
	}
	p.hub.mu.RLock()
	node, ok := p.hub.nodes[p.name]
	valid := ok && node.gen == p.nodeGen && (attrName == "subsystem" || node.hasAttr(attrName))
	p.hub.mu.RUnlock()
	return valid
}

func (p *supplyDirProvider) Lookup(_ context.Context, attrName string) (sys.DynamicEntry, bool) {
	p.hub.mu.RLock()
	node, ok := p.hub.nodes[p.name]
	valid := ok && node.gen == p.nodeGen && (attrName == "subsystem" || node.hasAttr(attrName))
	p.hub.mu.RUnlock()
	if !valid {
		return sys.DynamicEntry{}, false
	}
	if attrName == "subsystem" {
		return sys.DynamicEntry{
			Name:   "subsystem",
			Kind:   sys.DynamicEntrySymlink,
			Gen:    p.nodeGen,
			Target: "../../../../class/power_supply",
		}, true
	}
	return sys.DynamicEntry{
		Name:    attrName,
		Kind:    sys.DynamicEntryFile,
		Gen:     p.nodeGen,
		Content: p.attrContent(attrName),
	}, true
}

func (p *supplyDirProvider) List(_ context.Context) []sys.DynamicEntry {
	p.hub.mu.RLock()
	node, ok := p.hub.nodes[p.name]
	if !ok || node.gen != p.nodeGen {
		p.hub.mu.RUnlock()
		return nil
	}
	attrs := node.attrs()
	p.hub.mu.RUnlock()

	out := make([]sys.DynamicEntry, 0, len(attrs)+2)
	out = append(out,
		sys.DynamicEntry{
			Name:   "subsystem",
			Kind:   sys.DynamicEntrySymlink,
			Gen:    p.nodeGen,
			Target: "../../../../class/power_supply",
		},
		sys.DynamicEntry{
			Name:    "uevent",
			Kind:    sys.DynamicEntryFile,
			Gen:     p.nodeGen,
			Content: p.attrContent("uevent"),
		},
	)
	for _, kv := range attrs {
		out = append(out, sys.DynamicEntry{
			Name:    kv[0],
			Kind:    sys.DynamicEntryFile,
			Gen:     p.nodeGen,
			Content: p.attrContent(kv[0]),
		})
	}
	return sortDynamicEntries(out)
}

func (p *supplyDirProvider) attrContent(attrName string) sys.DynamicContent {
	return func(_ context.Context, buf *bytes.Buffer) error {
		p.hub.mu.RLock()
		node, ok := p.hub.nodes[p.name]
		if !ok || node.gen != p.nodeGen {
			p.hub.mu.RUnlock()
			return linuxerr.ENODEV
		}
		val, exists := node.readAttr(attrName)
		p.hub.mu.RUnlock()
		if !exists {
			return linuxerr.ENODATA
		}
		buf.WriteString(val)
		return nil
	}
}
