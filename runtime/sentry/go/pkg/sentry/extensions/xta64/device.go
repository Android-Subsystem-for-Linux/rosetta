// Package xta64 implements /dev/xta64 (xta64 = X86/X64 to A64), the guest Linux
// device through which an ordinary A64 program obtains the executor's x86/x64
// execution entry. The device only creates an immutable execution image; mapping
// it delivers the image to the current address space's executor over the
// existing ExecutorControl path.
package xta64

import (
	"encoding/binary"
	"math"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

// Device registers /dev/xta64 in one Kernel's VFS.
//
// +stateify savable
type Device struct{}

var _ vfs.Device = Device{}

func (d Device) Register(vfsObj *vfs.VirtualFilesystem) error {
	major, err := vfsObj.GetDynamicCharDevMajor()
	if err != nil {
		return err
	}
	return vfsObj.RegisterDevice(vfs.CharDevice, major, 0, d, &vfs.RegisterDeviceOptions{
		GroupName: "xta64", Pathname: "xta64", FilePerms: 0o666,
	})
}

func (Device) Open(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	fd := &deviceFD{}
	if err := fd.file.Init(fd, opts.Flags, auth.CredentialsFromContext(ctx), mnt, dentry, &vfs.FileDescriptionOptions{
		UseDentryMetadata: true, DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		return nil, err
	}
	return &fd.file, nil
}

// +stateify savable
type deviceFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription
}

func (*deviceFD) Release(context.Context) {}

// Ioctl implements SHIM_PREPARE_EXECUTION: it validates the configuration and
// returns a new O_CLOEXEC execution image FD. Whether the bridge cache lies in
// the address space is checked when the image is mapped.
func (*deviceFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	if args[1].Uint() != PrepareExecution {
		return 0, linuxerr.ENOTTY
	}
	config := make([]byte, ConfigSize)
	if _, err := io.CopyIn(ctx, args[2].Pointer(), config, usermem.IOOpts{}); err != nil {
		return 0, err
	}
	if !validConfig(config) {
		return 0, linuxerr.EINVAL
	}
	t := kernel.TaskFromContext(ctx)
	image, err := newImageFD(t, config)
	if err != nil {
		return 0, err
	}
	defer image.DecRef(t)
	number, err := t.NewFDFrom(0, image, kernel.FDFlags{CloseOnExec: true})
	return uintptr(number), err
}

func validConfig(config []byte) bool {
	isa := binary.LittleEndian.Uint32(config[ConfigISA:])
	flags := binary.LittleEndian.Uint32(config[ConfigFlags:])
	nanMode := config[ConfigNaNMode]
	roundMode := config[ConfigRoundMode]
	tsoMode := config[ConfigTSOMode]
	pad := config[ConfigPad]
	cpuFeatures := binary.LittleEndian.Uint32(config[ConfigCPUFeatures:])
	cache := binary.LittleEndian.Uint64(config[ConfigBridgeCache:])
	bitmap := binary.LittleEndian.Uint64(config[ConfigNativeCodeBitmap:])
	vaLimit := binary.LittleEndian.Uint64(config[ConfigNativeCodeVALimit:])
	if isa == 0 || isa&^uint32(ISAMask) != 0 ||
		flags != 0 ||
		nanMode >= NaNModes ||
		roundMode >= RoundModes ||
		tsoMode >= TSOModes ||
		pad != 0 ||
		cpuFeatures&^uint32(CPUFeaturesMask) != 0 ||
		cache%BridgeCacheAlign != 0 || cache > math.MaxUint64-BridgeCacheSize {
		return false
	}
	if bitmap != 0 && (bitmap%NativeCodeBitmapAlign != 0 ||
		isa&ISAX64 == 0 ||
		bitmap > math.MaxUint64-NativeCodeBitmapAlign ||
		cache != 0) {
		return false
	}
	if vaLimit != 0 && (bitmap == 0 || vaLimit%NativeCodeBitmapAlign != 0) {
		return false
	}
	for i := range SyscallSlots {
		offset := ConfigSyscallMap + i*2
		entry := binary.LittleEndian.Uint16(config[offset:])
		if entry > SyscallMax || (bitmap != 0 && entry != 0) {
			return false
		}
	}
	return true
}

// newImageFD writes the configuration into a fresh 16 KiB (ImageSize) memfd.
// The image never changes afterwards, and only its read-only mappings are exposed.
func newImageFD(t *kernel.Task, config []byte) (*vfs.FileDescription, error) {
	memfd, err := unix.MemfdCreate("shim-execution", unix.MFD_CLOEXEC)
	if err != nil {
		return nil, err
	}
	image := &imageFD{}
	if err := image.backing.init(memfd, config); err != nil {
		_ = unix.Close(memfd)
		return nil, err
	}
	vd := t.Kernel().VFS().NewAnonVirtualDentry("shim-execution")
	defer vd.DecRef(t)
	if err := image.file.Init(image, linux.O_RDONLY, auth.CredentialsFromContext(t), vd.Mount(), vd.Dentry(), &vfs.FileDescriptionOptions{}); err != nil {
		image.backing.MappableRelease()
		return nil, err
	}
	return &image.file, nil
}
