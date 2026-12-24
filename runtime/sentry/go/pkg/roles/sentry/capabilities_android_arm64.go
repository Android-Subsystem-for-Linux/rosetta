//go:build android && arm64

package sentry

import (
	"fmt"
	"maps"
	"slices"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"google.golang.org/protobuf/proto"
	"gvisor.dev/gvisor/pkg/abi"
	"gvisor.dev/gvisor/pkg/cpuid"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
)

func (*Sentry) CPUFeatures() ([]byte, error) {
	features := cpuid.HostFeatureSet().Fixed()
	return proto.Marshal(&hostedpb.CpuFeatures{Names: features.FeatureNames(), Bitmask: features.FeatureMask()})
}

func (*Sentry) SyscallCompatibility(os, archName string) ([]byte, error) {
	table, ok := kernel.LookupSyscallTable(abi.Linux, arch.Host)
	tableOS, tableArch := abi.Linux.String(), arch.Host.String()
	if !ok || (os != "all" && os != tableOS) || (archName != "all" && archName != tableArch) {
		return nil, fmt.Errorf("sentry: 没有 %s/%s 的系统调用表", os, archName)
	}
	entries := make([]*hostedpb.SyscallCompatibility_Entry, 0, len(table.Table))
	for _, number := range slices.Sorted(maps.Keys(table.Table)) {
		call := table.Table[number]
		entries = append(entries, &hostedpb.SyscallCompatibility_Entry{
			Number: uint32(number), Name: call.Name, Support: call.SupportLevel.String(), Note: call.Note, Urls: call.URLs,
		})
	}
	return proto.Marshal(&hostedpb.SyscallCompatibility{Os: tableOS, Arch: tableArch, Entries: entries})
}
