//go:build linux || android

package boot

import (
	stdcontext "context"
	"fmt"
	"maps"
	"path/filepath"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/bluetooth"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/powersupply"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/usb"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/v4l2"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/vinput"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/virtgpu"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/vtpm"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// kernelDeviceSet owns the optional virtual host-backed devices attached to one
// Sentry Runtime (display/input, V4L2 codec/camera, vTPM, Bluetooth, and inference).
type kernelDeviceSet struct {
	ahbBroker          *hostdev.AhbBroker
	gpu                *virtgpu.Device
	input              *vinput.Hub
	graphicsCaps       virtgpu.HostCaps
	v4l2Nodes          []v4l2.SysfsNode
	codecActive        bool
	codecRequested     bool
	cameraRequested    bool
	tpm                *vtpm.Device
	bt                 *bluetooth.Stack
	usb                *usb.Hub
	power              *powersupply.Hub
	inferenceSocket    string
	ensureInference    hostdev.EnsureHostFunc
	inference          *inferenceSession
	inferenceRequested bool
}

func (d *kernelDeviceSet) virtgpuEnabled() bool {
	return d.gpu != nil
}

func (d *kernelDeviceSet) requiresUdev() bool {
	return d.virtgpuEnabled() || len(d.v4l2Nodes) > 0 || d.tpm != nil || d.bt != nil || d.usb != nil
}

func (d *kernelDeviceSet) hasOptionalPowerUdev() bool {
	return d.power != nil && d.power.HasSupplies()
}

// parseBoolAnnotation parses an optional strict "true"/"false" OCI annotation.
// It returns (value, present, error).
func parseBoolAnnotation(spec *specs.Spec, key string) (bool, bool, error) {
	if spec == nil || spec.Annotations == nil {
		return false, false, nil
	}
	raw, ok := spec.Annotations[key]
	if !ok {
		return false, false, nil
	}
	switch raw {
	case "true":
		return true, true, nil
	case "false":
		return false, true, nil
	default:
		return false, true, fmt.Errorf("boot: %s must be \"true\" or \"false\", got %q", key, raw)
	}
}

func usbEnabled(spec *specs.Spec) (bool, error) {
	enabled, _, err := parseBoolAnnotation(spec, mountspec.USBAnnotation)
	return enabled, err
}

// USBHub returns the container's virtual USB Hub when dev.asl.usb=true, or nil.
func (r *Runtime) USBHub() *usb.Hub {
	if r == nil {
		return nil
	}
	return r.devices.usb
}

// PowerSupplyHub returns the container's virtual power_supply Hub.
func (r *Runtime) PowerSupplyHub() *powersupply.Hub {
	if r == nil {
		return nil
	}
	return r.devices.power
}

func installDevices(k *kernel.Kernel, opts kernelOptions, runtimeOpts RuntimeOptions) (kernelDeviceSet, error) {
	var ensureCodec, ensureCamera v4l2.EnsureHostFunc
	var ensureBluetooth bluetooth.EnsureHostFunc
	var ensureInference hostdev.EnsureHostFunc
	if runtimeOpts.EnsureSingleton != nil {
		ensureCodec = func(ctx stdcontext.Context) error {
			return runtimeOpts.EnsureSingleton(ctx, SingletonCodecType)
		}
		ensureCamera = func(ctx stdcontext.Context) error {
			return runtimeOpts.EnsureSingleton(ctx, SingletonCameraType)
		}
		ensureBluetooth = func(ctx stdcontext.Context) error {
			return runtimeOpts.EnsureSingleton(ctx, SingletonBluetoothType)
		}
		ensureInference = func(ctx stdcontext.Context) error {
			return runtimeOpts.EnsureSingleton(ctx, SingletonInferenceType)
		}
	}

	out := kernelDeviceSet{
		ahbBroker:          hostdev.NewAhbBroker(),
		codecRequested:     opts.codecSocket != "",
		cameraRequested:    opts.cameraSocket != "",
		inferenceSocket:    opts.inferenceSocket,
		ensureInference:    ensureInference,
		inferenceRequested: opts.inferenceSocket != "",
	}
	ok := false
	defer func() {
		if !ok {
			out.close(k)
		}
	}()

	if opts.bluetoothSocket != "" {
		btStack, err := bluetooth.Install(k, opts.bluetoothSocket, ensureBluetooth)
		if err != nil {
			return kernelDeviceSet{}, fmt.Errorf("boot: 初始化虚拟蓝牙控制器: %w", err)
		}
		out.bt = btStack
	}

	vfsObj := k.VFS()
	if opts.virtgpuSocket != "" {
		dir := filepath.Dir(opts.virtgpuSocket)
		kmsSocket := filepath.Join(dir, "kms")
		inputSocket := filepath.Join(dir, "input")
		out.graphicsCaps = virtgpu.QueryHostCaps(opts.virtgpuSocket)
		out.gpu = virtgpu.NewDevice(k.SupervisorContext(), k.RootNetworkNamespace(), k.MonotonicClock(), opts.virtgpuSocket, kmsSocket, out.ahbBroker)
		if err := out.gpu.Register(vfsObj); err != nil {
			return kernelDeviceSet{}, fmt.Errorf("boot: 注册虚拟 DRM 设备: %w", err)
		}
		out.input = vinput.NewHub(inputSocket, k.MonotonicClock(), k.RealtimeClock())
		if err := out.input.Register(vfsObj); err != nil {
			return kernelDeviceSet{}, fmt.Errorf("boot: 注册虚拟输入设备: %w", err)
		}
	}

	v4l2Nodes, codecActive, err := registerV4L2Devices(k, vfsObj, opts.codecSocket, opts.cameraSocket, ensureCodec, ensureCamera, out.ahbBroker)
	if err != nil {
		return kernelDeviceSet{}, err
	}
	out.v4l2Nodes = v4l2Nodes
	out.codecActive = codecActive

	if opts.tpmSocket != "" {
		out.tpm = vtpm.NewDevice(opts.tpmSocket)
		if err := out.tpm.Register(vfsObj); err != nil {
			return kernelDeviceSet{}, fmt.Errorf("boot: 注册虚拟 TPM 2.0 设备: %w", err)
		}
	}

	if opts.usbEnabled {
		out.usb = usb.NewHub(k, runtimeOpts.USBHost, runtimeOpts.InitialUSBDevices)
	}
	out.power = powersupply.NewHub(k, runtimeOpts.InitialPowerSupply)

	ok = true
	return out, nil
}

func registerV4L2Devices(
	k *kernel.Kernel,
	vfsObj *vfs.VirtualFilesystem,
	codecSocket, cameraSocket string,
	ensureCodec, ensureCamera v4l2.EnsureHostFunc,
	ahbBroker *hostdev.AhbBroker,
) ([]v4l2.SysfsNode, bool, error) {
	var nodes []v4l2.SysfsNode
	codecActive := false
	if codecSocket != "" {
		probe, err := v4l2.ProbeCodec(stdcontext.Background(), codecSocket, ensureCodec)
		if err != nil {
			log.Warningf("boot: 探测硬编解码器 %q 失败: %v", codecSocket, err)
		} else {
			if probe.HasDecoder {
				dec := v4l2.NewDecoderDevice(codecSocket, ensureCodec, ahbBroker)
				if err := dec.Register(vfsObj); err != nil {
					return nil, false, fmt.Errorf("boot: 注册虚拟 V4L2 视频解码节点: %w", err)
				}
				nodes = append(nodes, dec.SysfsNode())
				codecActive = true
			}
			if probe.HasEncoder {
				enc := v4l2.NewEncoderDevice(codecSocket, ensureCodec, ahbBroker)
				if err := enc.Register(vfsObj); err != nil {
					return nil, false, fmt.Errorf("boot: 注册虚拟 V4L2 视频编码节点: %w", err)
				}
				nodes = append(nodes, enc.SysfsNode())
				codecActive = true
			}
		}
	}
	if cameraSocket != "" {
		cameras, err := v4l2.ProbeCameras(stdcontext.Background(), cameraSocket, ensureCamera)
		if err != nil {
			log.Warningf("boot: 探测摄像头 %q 失败: %v", cameraSocket, err)
		} else {
			for i, info := range cameras {
				minor := uint32(v4l2.CameraMinorBase + i)
				if minor >= v4l2.DecoderMinor {
					break
				}
				cam := v4l2.NewCameraDevice(cameraSocket, minor, info, ensureCamera, ahbBroker, k.MonotonicClock())
				if err := cam.Register(vfsObj); err != nil {
					return nil, false, fmt.Errorf("boot: 注册虚拟 V4L2 摄像头节点 video%d: %w", minor, err)
				}
				nodes = append(nodes, cam.SysfsNode())
			}
		}
	}
	return nodes, codecActive, nil
}

func (d *kernelDeviceSet) startInference(k *kernel.Kernel, creds *auth.Credentials, mns *vfs.MountNamespace) {
	if d.inferenceSocket == "" || d.inference != nil {
		return
	}
	d.inference = startInferenceSession(d.inferenceSocket, k, creds, mns, d.ensureInference)
}

func (d *kernelDeviceSet) startUSB(creds *auth.Credentials, mns *vfs.MountNamespace) {
	if d.usb != nil {
		d.usb.Start(creds, mns)
	}
}

func (d *kernelDeviceSet) addUSBMountNamespace(mns *vfs.MountNamespace) {
	if d.usb != nil {
		d.usb.AddMountNamespace(mns)
	}
}

func (d *kernelDeviceSet) removeUSBMountNamespace(mns *vfs.MountNamespace) {
	if d.usb != nil {
		d.usb.RemoveMountNamespace(mns)
	}
}

func (d *kernelDeviceSet) startPowerSupply(creds *auth.Credentials, mns *vfs.MountNamespace) {
	if d.power != nil {
		d.power.Start(creds, mns)
	}
}

func (d *kernelDeviceSet) addPowerSupplyMountNamespace(mns *vfs.MountNamespace) {
	if d.power != nil {
		d.power.AddMountNamespace(mns)
	}
}

func (d *kernelDeviceSet) removePowerSupplyMountNamespace(mns *vfs.MountNamespace) {
	if d.power != nil {
		d.power.RemoveMountNamespace(mns)
	}
}

func (d *kernelDeviceSet) close(k *kernel.Kernel) {
	if d.power != nil {
		d.power.Close()
		d.power = nil
	}
	if d.usb != nil {
		d.usb.Close()
		d.usb = nil
	}
	if d.inference != nil {
		d.inference.close(k)
		d.inference = nil
	}
	if d.input != nil {
		d.input.Close()
		d.input = nil
	}
	if d.gpu != nil {
		d.gpu.Close()
		d.gpu = nil
	}
	if d.tpm != nil {
		d.tpm.Close()
		d.tpm = nil
	}
	if d.bt != nil {
		bluetooth.Remove(k, d.bt)
		d.bt = nil
	}
}

func (d *kernelDeviceSet) buildCustomSysfs() *sys.CustomSysfs {
	if !d.requiresUdev() && d.power == nil {
		return nil
	}
	custom := &sys.CustomSysfs{}
	if d.virtgpuEnabled() {
		d.gpu.PopulateSysfs(custom)
		vinput.PopulateSysfs(custom)
	}
	if len(d.v4l2Nodes) > 0 {
		v4l2.PopulateSysfs(custom, d.v4l2Nodes)
	}
	if d.tpm != nil {
		d.tpm.PopulateSysfs(custom)
	}
	if d.bt != nil {
		d.bt.PopulateSysfs(custom)
	}
	if d.usb != nil {
		d.usb.PopulateSysfs(custom)
	}
	if d.power != nil {
		d.power.PopulateSysfs(custom)
	}
	return custom
}

func (d *kernelDeviceSet) udevEntries() map[string]string {
	entries := make(map[string]string)
	if d.virtgpuEnabled() {
		entries[fmt.Sprintf("c%d:%d", virtgpu.CharMajor, virtgpu.CardMinor)] = "I:1000000\n" +
			"E:ID_SEAT=seat0\n" +
			"E:ID_FOR_SEAT=drm-platform-virtio_gpu\n" +
			"E:ID_PATH=platform-virtio_gpu\n" +
			"E:ID_PATH_TAG=platform-virtio_gpu\n" +
			"E:DEVTYPE=drm_minor\n" +
			"G:seat\nG:master-of-seat\nG:uaccess\n" +
			"Q:seat\nQ:master-of-seat\nQ:uaccess\n"
		entries[fmt.Sprintf("c%d:%d", virtgpu.CharMajor, virtgpu.RenderMinor)] = "I:1000000\n" +
			"E:ID_SEAT=seat0\n" +
			"E:ID_PATH=platform-virtio_gpu\n" +
			"E:ID_PATH_TAG=platform-virtio_gpu\n" +
			"E:DEVTYPE=drm_minor\n" +
			"G:uaccess\nQ:uaccess\n"
		maps.Copy(entries, vinput.UdevEntries())
	}
	if len(d.v4l2Nodes) > 0 {
		maps.Copy(entries, v4l2.UdevEntries(d.v4l2Nodes))
	}
	if d.tpm != nil {
		entries[fmt.Sprintf("c%d:%d", vtpm.RawMajor, vtpm.RawMinor)] = "I:1000000\nG:systemd\nQ:systemd\n"
		if rmMajor := d.tpm.RMMajor(); rmMajor != 0 {
			entries[fmt.Sprintf("c%d:%d", rmMajor, vtpm.RMMinor)] = "I:1000000\nG:systemd\nQ:systemd\n"
		}
	}
	if d.usb != nil {
		maps.Copy(entries, d.usb.UdevEntries())
	}
	if d.power != nil {
		maps.Copy(entries, d.power.UdevEntries())
	}
	return entries
}

func (d *kernelDeviceSet) validateCheckpoint(spec *specs.Spec) error {
	return validateNonCheckpointableDevices("checkpoint", spec,
		d.virtgpuEnabled(),
		d.codecRequested || d.codecActive,
		d.cameraRequested,
		d.bt != nil,
		d.inferenceRequested || d.inference != nil,
		d.usb != nil,
	)
}

func validateRestoreDevices(spec *specs.Spec, opts kernelOptions) error {
	if err := validateNonCheckpointableDevices("restore", spec,
		opts.virtgpuSocket != "",
		opts.codecSocket != "",
		opts.cameraSocket != "",
		opts.bluetoothSocket != "",
		opts.inferenceSocket != "",
		opts.usbEnabled,
	); err != nil {
		return err
	}
	if opts.fontsEnabled {
		return fmt.Errorf("boot: 开启宿主机字体共享的容器不支持 restore")
	}
	return nil
}

func validateNonCheckpointableDevices(op string, spec *specs.Spec, hasGPU, hasCodec, hasCamera, hasBT, hasInference, hasUSB bool) error {
	var anns map[string]string
	if spec != nil {
		anns = spec.Annotations
	}
	if hasGPU || anns[mountspec.GraphicsAnnotation] == "true" || anns[mountspec.VirtgpuSocketAnnotation] != "" {
		return fmt.Errorf("boot: 开启显示或 virtgpu 的容器不支持 %s", op)
	}
	if hasCodec || anns[mountspec.CodecAnnotation] == "true" || anns[mountspec.CodecSocketAnnotation] != "" {
		return fmt.Errorf("boot: 开启硬编解码器的容器不支持 %s", op)
	}
	if hasCamera || anns[mountspec.CameraAnnotation] == "true" || anns[mountspec.CameraSocketAnnotation] != "" {
		return fmt.Errorf("boot: 开启摄像头的容器不支持 %s", op)
	}
	if hasBT || anns[mountspec.BluetoothAnnotation] == "true" || anns[mountspec.BluetoothSocketAnnotation] != "" {
		return fmt.Errorf("boot: 开启蓝牙的容器不支持 %s", op)
	}
	if hasInference || anns[mountspec.InferenceAnnotation] == "true" || anns[mountspec.InferenceSocketAnnotation] != "" {
		return fmt.Errorf("boot: 开启 NPU 推理的容器不支持 %s", op)
	}
	if hasUSB || anns[mountspec.USBAnnotation] == "true" {
		return fmt.Errorf("boot: 开启 USB 直通的容器不支持 %s", op)
	}
	return nil
}
