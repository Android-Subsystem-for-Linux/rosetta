//go:build android && arm64

package sentry

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"path/filepath"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/foundation/go/logcat"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/foundation/go/proctitle"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/assets"
	hostedhost "github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/host"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/proxy"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/boot"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"google.golang.org/protobuf/proto"
	"gvisor.dev/gvisor/pkg/cpuid"
)

// Boot 是 SentryControl.initialize 的首启语义入口(Kotlin SentryService 调用):
// 按 specJSON 与 encoded Rootfs 准备平台与文件源,返回可被 gobind 方法驱动的 Sentry 实例。
//
//gobind:export
func Boot(
	ctx context.Context,
	containerID, dataDir, specJSON string,
	rootfs []byte,
	hostFontImagesJSON string,
	caCertsPEM []byte,
	initialUSBDevices []proxy.USBDeviceSnapshot,
	initialPowerSupply proxy.PowerSupplySnapshot,
	session proxy.SentryHostProxy,
) (*Sentry, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	s, err := bootWithHost(
		containerID, dataDir, specJSON, rootfs, hostFontImagesJSON, caCertsPEM, initialUSBDevices, initialPowerSupply,
		session, session, hostedhost.New(session, session, session),
	)
	if err != nil {
		return nil, err
	}
	if err := ctx.Err(); err != nil {
		s.shutdown(nil)
		return nil, err
	}
	return s, nil
}

// BootWithTransport 供脱离 Android Zygote 运行的独立 CLI 探针注入自定义执行端传输实现。
func BootWithTransport(
	containerID, dataDir, specJSON string,
	rootfs []byte,
	process proxy.ProcessHost,
	apk proxy.AssetFiles,
	openTransport func(proxy.SpawnedExecutor) (hostedhost.ExecutorTransport, error),
) (*Sentry, error) {
	return bootWithHost(
		containerID, dataDir, specJSON, rootfs, "", nil, nil, proxy.PowerSupplySnapshot{}, process, apk,
		hostedhost.NewWithTransport(process, apk, openTransport),
	)
}

func bootWithHost(
	containerID, dataDir, specJSON string,
	rootfs []byte,
	hostFontImagesJSON string,
	caCertsPEM []byte,
	initialUSBDevices []proxy.USBDeviceSnapshot,
	initialPowerSupply proxy.PowerSupplySnapshot,
	process proxy.ProcessHost,
	apk proxy.AssetFiles,
	host *hostedhost.Host,
) (*Sentry, error) {
	if err := proctitle.Set("runsc-sandbox"); err != nil {
		androidLog.Write(logcat.Warn, fmt.Sprintf("the sentry keeps its component name: %v", err))
	}
	if containerID == "" || !filepath.IsAbs(dataDir) || specJSON == "" || process == nil {
		return nil, fmt.Errorf("sentry: 启动参数不完整")
	}
	var spec specs.Spec
	if err := json.Unmarshal([]byte(specJSON), &spec); err != nil {
		return nil, fmt.Errorf("sentry: OCI spec: %w", err)
	}
	var mounts hostedpb.Rootfs
	if err := proto.Unmarshal(rootfs, &mounts); err != nil {
		return nil, fmt.Errorf("sentry: rootfs: %w", err)
	}
	srcs, err := boot.SourcesForSpec(&spec, &mounts)
	if err != nil {
		return nil, err
	}
	hostFontImages, err := boot.ParseHostFontImagesJSON(hostFontImagesJSON)
	if err != nil {
		return nil, err
	}
	var initialCACerts []byte
	var initialCACertsGen uint64
	if len(caCertsPEM) > 0 {
		if err := boot.ValidateCACertsPEM(caCertsPEM); err != nil {
			return nil, err
		}
		initialCACerts = bytes.Clone(caCertsPEM)
		initialCACertsGen = 1
	}
	if apk != nil {
		// Delegate through Host so SwapHost keeps one unified session surface.
		apk = host
	}
	usbSnapshots := make(map[uint32]proxy.USBDeviceSnapshot, len(initialUSBDevices))
	for _, dev := range initialUSBDevices {
		usbSnapshots[dev.DeviceID] = dev
	}
	// 向客体暴露宿主 HWCAP(白名单见 cpuid.AllowedHWCap1/2)。
	cpuid.Initialize()
	done, finish := context.WithCancel(context.Background())
	return &Sentry{
		containerID: containerID, dataDir: dataDir,
		spec: spec, sources: srcs, hostFontImages: hostFontImages, host: host, resources: assets.New(apk),
		caCertsPEM: initialCACerts, caCertsGen: initialCACertsGen,
		usbSnapshots: usbSnapshots,
		power:        powerSupplyState{snapshot: clonePowerSupplySnapshot(initialPowerSupply)},
		status:       hostedpb.ContainerStatus_CONTAINER_CREATED, done: done, finish: finish,
	}, nil
}
