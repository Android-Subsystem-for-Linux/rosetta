//go:build (linux || android) && arm64

package boot

import (
	"errors"
	"fmt"
	"io"
	"path"
	"strings"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/systemruntime"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func (r *Runtime) checkSystemRuntimeMounts() error {
	reserved := []string{
		systemruntime.Box64Path, systemruntime.LibrariesPath,
		systemruntime.CachePath, systemruntime.LicensesPath,
	}
	for _, mount := range r.Spec.Mounts {
		destination := path.Clean(mount.Destination)
		for _, target := range reserved {
			if destination == target || strings.HasPrefix(target, destination+"/") ||
				strings.HasPrefix(destination, target+"/") {
				return fmt.Errorf("boot: OCI 挂载 %q 与系统组件 %q 冲突", destination, target)
			}
		}
	}
	return nil
}

func (r *Runtime) installSystemRuntime(namespace *vfs.MountNamespace) error {
	ctx := r.Kernel.SupervisorContext()
	root := namespace.Root(ctx)
	defer root.DecRef(ctx)
	libraryDir := systemruntime.LibrariesPath
	operation := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(libraryDir)}
	if _, err := r.Kernel.VFS().StatAt(ctx, r.SetupCreds, operation,
		&vfs.StatOptions{Mask: linux.STATX_TYPE}); err == nil {
		return fmt.Errorf("boot: 系统运行库路径 %q 已被占用", libraryDir)
	} else if !linuxerr.Equals(linuxerr.ENOENT, err) {
		return err
	}
	if err := r.Kernel.VFS().MkdirAllAt(ctx, libraryDir, root, r.SetupCreds,
		&vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
		return err
	}
	if err := r.installSystemFile(root, systemruntime.Box64Path, "box64", 0o555); err != nil {
		return err
	}
	libraries, err := systemruntime.ReadDir("lib")
	if err != nil {
		return err
	}
	for _, file := range libraries {
		if file.IsDir() {
			return fmt.Errorf("boot: 系统运行库清单含目录 %q", file.Name())
		}
		mode := uint16(0o555)
		if file.Name() == "box64rc" {
			mode = 0o444
		}
		if err := r.installSystemFile(root,
			path.Join(libraryDir, file.Name()), "lib/"+file.Name(), mode); err != nil {
			return err
		}
	}
	licenses, err := systemruntime.ReadDir("licenses")
	if err != nil {
		return err
	}
	for _, license := range licenses {
		if license.IsDir() {
			return fmt.Errorf("boot: 许可证清单含目录 %q", license.Name())
		}
		if err := r.installSystemFile(root,
			path.Join(systemruntime.LicensesPath, license.Name()),
			"licenses/"+license.Name(), 0o444); err != nil {
			return err
		}
	}
	// box64 的 PT_INTERP 是短别名 <LibrariesPath>/ld:官方二进制的
	// .interp 串长有限,完整 ld-linux 路径放不下,全量 patchelf 重排
	// 又会产生 gVisor 拒载的交叠 PT_LOAD,故用符号链接做别名。
	alias := &vfs.PathOperation{Root: root, Start: root,
		Path: fspath.Parse(libraryDir + "/ld")}
	if err := r.Kernel.VFS().SymlinkAt(ctx, r.SetupCreds, alias,
		"ld-linux-aarch64.so.1"); err != nil {
		return fmt.Errorf("boot: 运行库加载器别名: %w", err)
	}
	return nil
}

func (r *Runtime) installSystemFile(root vfs.VirtualDentry, destination, asset string, mode uint16) error {
	ctx := r.Kernel.SupervisorContext()
	input, err := systemruntime.Open(asset)
	if err != nil {
		return err
	}
	defer input.Close()
	if err := r.Kernel.VFS().MkdirAllAt(ctx, path.Dir(destination), root, r.SetupCreds,
		&vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
		return err
	}
	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(destination)}
	file, err := r.Kernel.VFS().OpenAt(ctx, r.SetupCreds, target,
		&vfs.OpenOptions{Flags: linux.O_CREAT | linux.O_EXCL | linux.O_WRONLY, Mode: 0o600})
	if err != nil {
		return fmt.Errorf("boot: 创建系统文件 %q: %w", destination, err)
	}
	defer file.DecRef(ctx)
	buffer := make([]byte, 128<<10)
	for {
		read, readErr := input.Read(buffer)
		if read != 0 {
			written, writeErr := file.Write(ctx, usermem.BytesIOSequence(buffer[:read]), vfs.WriteOptions{})
			if writeErr != nil {
				return writeErr
			}
			if written != int64(read) {
				return io.ErrShortWrite
			}
		}
		if errors.Is(readErr, io.EOF) {
			break
		}
		if readErr != nil {
			return readErr
		}
	}
	return r.Kernel.VFS().SetStatAt(ctx, r.SetupCreds, target,
		&vfs.SetStatOptions{Stat: linux.Statx{Mask: linux.STATX_MODE,
			Mode: linux.ModeRegular | mode}})
}
