//go:build linux || android

package hostdev

import (
	"bytes"
	"encoding/binary"
	"fmt"
	"strings"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/sentry/inet"
	"gvisor.dev/gvisor/pkg/sentry/socket/netlink"
)

const (
	udevMonitorMagic      = uint32(0xfeedcafe)
	udevMonitorHeaderSize = 40
	ueventGroupKernel     = uint32(1)
	ueventGroupUdev       = uint32(2)
)

// UeventSpec describes a synthetic kobject uevent to broadcast to both
// NETLINK_KOBJECT_UEVENT group 1 (kernel ASCII) and group 2 (libudev binary).
type UeventSpec struct {
	Action        string
	DevPath       string
	Subsystem     string
	DevType       string
	KernelDevName string
	UdevDevName   string
	Major         uint32
	Minor         uint32
	HasDevNumbers bool
	Seqnum        uint64
	Extra         [][2]string
	UdevExtra     [][2]string
	Tags          []string
}

// BroadcastUevent delivers a kobject uevent to NETLINK_KOBJECT_UEVENT group 1
// (kernel ASCII format) and group 2 (libudev 40-byte binary header with
// MurmurHash2 subsystem/devtype/tag bloom hashes).
func BroadcastUevent(ctx context.Context, netns *inet.Namespace, spec UeventSpec) {
	if netns == nil {
		return
	}
	netlink.BroadcastMulticast(ctx, netns, linux.NETLINK_KOBJECT_UEVENT, ueventGroupKernel, BuildKernelUeventPayload(spec))
	netlink.BroadcastMulticast(ctx, netns, linux.NETLINK_KOBJECT_UEVENT, ueventGroupUdev, BuildUdevUeventPayload(spec))
}

// BuildKernelUeventPayload encodes the group 1 NUL-delimited kernel uevent.
func BuildKernelUeventPayload(spec UeventSpec) []byte {
	var b bytes.Buffer
	writeZ := func(s string) {
		b.WriteString(s)
		b.WriteByte(0)
	}
	writeZ(spec.Action + "@" + spec.DevPath)
	writeZ("ACTION=" + spec.Action)
	writeZ("DEVPATH=" + spec.DevPath)
	writeZ("SUBSYSTEM=" + spec.Subsystem)
	if spec.DevType != "" {
		writeZ("DEVTYPE=" + spec.DevType)
	}
	if spec.KernelDevName != "" {
		writeZ("DEVNAME=" + spec.KernelDevName)
	}
	if spec.HasDevNumbers {
		writeZ(fmt.Sprintf("MAJOR=%d", spec.Major))
		writeZ(fmt.Sprintf("MINOR=%d", spec.Minor))
	}
	for _, kv := range spec.Extra {
		writeZ(kv[0] + "=" + kv[1])
	}
	writeZ(fmt.Sprintf("SEQNUM=%d", spec.Seqnum))
	return b.Bytes()
}

// BuildUdevUeventPayload encodes the group 2 libudev monitor message with its
// 40-byte header and MurmurHash2 filter hashes.
func BuildUdevUeventPayload(spec UeventSpec) []byte {
	var props bytes.Buffer
	writeZ := func(s string) {
		props.WriteString(s)
		props.WriteByte(0)
	}
	writeZ("ACTION=" + spec.Action)
	writeZ("DEVPATH=" + spec.DevPath)
	writeZ("SUBSYSTEM=" + spec.Subsystem)
	if spec.DevType != "" {
		writeZ("DEVTYPE=" + spec.DevType)
	}
	if spec.UdevDevName != "" {
		writeZ("DEVNAME=" + spec.UdevDevName)
	}
	if spec.HasDevNumbers {
		writeZ(fmt.Sprintf("MAJOR=%d", spec.Major))
		writeZ(fmt.Sprintf("MINOR=%d", spec.Minor))
	}
	for _, kv := range spec.Extra {
		writeZ(kv[0] + "=" + kv[1])
	}
	writeZ(fmt.Sprintf("SEQNUM=%d", spec.Seqnum))
	writeZ("USEC_INITIALIZED=1000000")
	for _, kv := range spec.UdevExtra {
		writeZ(kv[0] + "=" + kv[1])
	}
	if len(spec.Tags) > 0 {
		tagLine := ":" + strings.Join(spec.Tags, ":") + ":"
		writeZ("TAGS=" + tagLine)
		writeZ("CURRENT_TAGS=" + tagLine)
	}

	propBytes := props.Bytes()
	out := make([]byte, udevMonitorHeaderSize+len(propBytes))
	copy(out[0:8], "libudev\x00")
	binary.BigEndian.PutUint32(out[8:12], udevMonitorMagic)
	binary.LittleEndian.PutUint32(out[12:16], udevMonitorHeaderSize)
	binary.LittleEndian.PutUint32(out[16:20], udevMonitorHeaderSize)
	binary.LittleEndian.PutUint32(out[20:24], uint32(len(propBytes)))
	binary.BigEndian.PutUint32(out[24:28], murmurHash2(spec.Subsystem))
	if spec.DevType != "" {
		binary.BigEndian.PutUint32(out[28:32], murmurHash2(spec.DevType))
	}
	bloom := udevTagBloom(spec.Tags...)
	binary.BigEndian.PutUint32(out[32:36], uint32(bloom>>32))
	binary.BigEndian.PutUint32(out[36:40], uint32(bloom))
	copy(out[udevMonitorHeaderSize:], propBytes)
	return out
}

// murmurHash2 implements systemd's string_hash32 / MurmurHash2 (seed = 0,
// m = 0x5bd1e995, r = 24) used by libudev BPF socket filters.
func murmurHash2(s string) uint32 {
	const (
		m = uint32(0x5bd1e995)
		r = 24
	)
	data := []byte(s)
	h := uint32(len(data))
	for len(data) >= 4 {
		k := binary.LittleEndian.Uint32(data[:4])
		k *= m
		k ^= k >> r
		k *= m
		h *= m
		h ^= k
		data = data[4:]
	}
	switch len(data) {
	case 3:
		h ^= uint32(data[2]) << 16
		fallthrough
	case 2:
		h ^= uint32(data[1]) << 8
		fallthrough
	case 1:
		h ^= uint32(data[0])
		h *= m
	}
	h ^= h >> 13
	h *= m
	h ^= h >> 15
	return h
}

func udevTagBloom(tags ...string) uint64 {
	var bits uint64
	for _, tag := range tags {
		h := murmurHash2(tag)
		bits |= 1 << (h & 63)
		bits |= 1 << ((h >> 6) & 63)
		bits |= 1 << ((h >> 12) & 63)
		bits |= 1 << ((h >> 18) & 63)
	}
	return bits
}
