//go:build linux || android

package boot

import (
	"fmt"
	"path"
	"slices"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/assets"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/checkpoint"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/erofs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

const (
	graphicsAnnotation        = "dev.asl.graphics"
	virtgpuSocketAnnotation   = "dev.asl.virtgpu.socket"
	audioAnnotation           = "dev.asl.audio"
	inferenceAnnotation       = "dev.asl.inference"
	inferenceSocketAnnotation = "dev.asl.inference.socket"
)

var coreResourceSubdirs = [...]string{"glibc", "init", "xta64"}

type featureImageSpec struct {
	featureName string
	mountSubdir string
}

var knownFeatureImages = [...]featureImageSpec{
	{featureName: "graphics", mountSubdir: "graphics"},
	{featureName: "codec", mountSubdir: "codec"},
	{featureName: "audio", mountSubdir: "audio"},
	{featureName: "inference", mountSubdir: "inference"},
}

func resourceImageCheckpointID(imageName string) checkpoint.ResourceID {
	return checkpoint.ResourceID{
		ContainerName: "asl",
		Path:          imageName,
	}
}

func erofsMountData(slice assets.ImageSlice) string {
	return fmt.Sprintf("ifd=%d,ioff=%d,isize=%d", slice.FD, slice.Offset, slice.Length)
}

func mountResourceImage(k *kernel.Kernel, creds *auth.Credentials, resources assets.Resources, imageName string) (*vfs.Mount, error) {
	if resources == nil {
		return nil, fmt.Errorf("缺少运行资源提供器 %q", imageName)
	}
	slice, err := resources.OpenImage(imageName)
	if err != nil {
		return nil, fmt.Errorf("打开镜像 FD: %w", err)
	}
	// MountDisconnected transfers ownership of slice.FD to fsimpl/erofs on both
	// success and error paths once GetFilesystem parses ifd.
	opts := &vfs.MountOptions{
		ReadOnly: true,
		GetFilesystemOptions: vfs.GetFilesystemOptions{
			InternalMount: true,
			Data:          erofsMountData(slice),
			InternalData: erofs.InternalFilesystemOptions{
				UniqueID: resourceImageCheckpointID(imageName),
			},
		},
	}
	return k.VFS().MountDisconnected(k.SupervisorContext(), creds, imageName, erofs.Name, opts)
}

func (r *Runtime) ensureErofsMountLocked(imageName string) (*vfs.Mount, error) {
	if mnt := r.erofsMounts[imageName]; mnt != nil {
		return mnt, nil
	}
	mnt, err := mountResourceImage(r.Kernel, r.RootCreds, r.resources, imageName)
	if err != nil {
		return nil, err
	}
	if r.erofsMounts == nil {
		r.erofsMounts = make(map[string]*vfs.Mount)
	}
	r.erofsMounts[imageName] = mnt
	return mnt, nil
}

func (r *Runtime) enabledFeatureImages(spec *specs.Spec, isRoot bool) []featureImageSpec {
	var enabled []featureImageSpec
	if spec != nil && (spec.Annotations[graphicsAnnotation] == "true" || spec.Annotations[virtgpuSocketAnnotation] != "") {
		enabled = append(enabled, featureImageSpec{featureName: "graphics", mountSubdir: "graphics"})
	}
	if isRoot && r.devices.codecActive {
		enabled = append(enabled, featureImageSpec{featureName: "codec", mountSubdir: "codec"})
	}
	if spec != nil && spec.Annotations[audioAnnotation] == "true" {
		enabled = append(enabled, featureImageSpec{featureName: "audio", mountSubdir: "audio"})
	}
	if spec != nil && (spec.Annotations[inferenceAnnotation] == "true" || spec.Annotations[inferenceSocketAnnotation] != "") {
		enabled = append(enabled, featureImageSpec{featureName: "inference", mountSubdir: "inference"})
	}
	return enabled
}

func (r *Runtime) mountedResourceImagesLocked() []string {
	seen := make(map[string]struct{}, len(r.erofsMounts)+len(r.restoredImages))
	for name := range r.erofsMounts {
		seen[name] = struct{}{}
	}
	for _, name := range r.restoredImages {
		seen[name] = struct{}{}
	}
	images := make([]string, 0, len(seen))
	for name := range seen {
		images = append(images, name)
	}
	slices.Sort(images)
	return images
}

func (r *Runtime) openCoreDentryLocked(ctx context.Context, rel string) (vfs.VirtualDentry, error) {
	vfsObj := r.Kernel.VFS()
	if coreMnt := r.erofsMounts[mountspec.CoreImageName]; coreMnt != nil {
		sourceRoot := vfs.MakeVirtualDentry(coreMnt, coreMnt.Root())
		return vfsObj.GetDentryAt(ctx, r.RootCreds, &vfs.PathOperation{
			Root:  sourceRoot,
			Start: sourceRoot,
			Path:  fspath.Parse(rel),
		}, &vfs.GetDentryOptions{})
	}
	trimmed := strings.TrimPrefix(path.Clean(rel), "/")
	optRel, ok := strings.CutPrefix(trimmed, "opt/")
	if !ok || optRel == "" {
		return vfs.VirtualDentry{}, fmt.Errorf("boot: 恢复后的核心资源不支持路径 %q", rel)
	}
	subdir, rest, _ := strings.Cut(optRel, "/")
	subMnt := r.coreSubmounts[subdir]
	if subMnt == nil {
		return vfs.VirtualDentry{}, fmt.Errorf("boot: 核心运行资源子挂载 %q 未就绪", subdir)
	}
	sourceRoot := vfs.MakeVirtualDentry(subMnt, subMnt.Root())
	subRel := "/"
	if rest != "" {
		subRel = "/" + rest
	}
	return vfsObj.GetDentryAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root:  sourceRoot,
		Start: sourceRoot,
		Path:  fspath.Parse(subRel),
	}, &vfs.GetDentryOptions{})
}

func (r *Runtime) connectReadOnlyDentry(ctx context.Context, nsRoot, source vfs.VirtualDentry, destination string) error {
	vfsObj := r.Kernel.VFS()
	mnt := vfsObj.NewDisconnectedMount(source.Mount().Filesystem(), source.Dentry(), &vfs.MountOptions{ReadOnly: true})
	defer mnt.DecRef(ctx)
	return vfsObj.ConnectMountAt(ctx, r.RootCreds, mnt, &vfs.PathOperation{
		Root:  nsRoot,
		Start: nsRoot,
		Path:  fspath.Parse(destination),
	})
}

// mountResourceSkeletonLocked mounts an initially writable 0555 tmpfs skeleton
// at /mnt/asl, populates /mnt/asl/opt/{glibc,init,xta64} from core.erofs and
// lazily mounts optional feature EROFS images for this container's spec. The
// caller seals the returned /mnt/asl mount read-only after applying spec.Mounts.
func (r *Runtime) mountResourceSkeletonLocked(ctx context.Context, mns *vfs.MountNamespace, spec *specs.Spec, isRoot bool) (*vfs.Mount, error) {
	if err := r.ensureMountTarget(mns, mountspec.MountPath); err != nil {
		return nil, fmt.Errorf("准备运行资源根目录 %q: %w", mountspec.MountPath, err)
	}
	vfsObj := r.Kernel.VFS()
	root := mns.Root(ctx)
	defer root.DecRef(ctx)

	aslTarget := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(mountspec.MountPath)}
	aslRootMnt, err := vfsObj.MountAt(ctx, r.RootCreds, "tmpfs", aslTarget, tmpfs.Name, &vfs.MountOptions{
		GetFilesystemOptions: vfs.GetFilesystemOptions{
			InternalMount: true,
			Data:          "mode=0555",
		},
	})
	if err != nil {
		return nil, fmt.Errorf("挂载运行资源骨架 %q: %w", mountspec.MountPath, err)
	}
	mkdir0555 := func(dir string) error {
		pop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(dir)}
		if err := vfsObj.MkdirAt(ctx, r.RootCreds, pop, &vfs.MkdirOptions{Mode: 0o555}); err != nil {
			return fmt.Errorf("创建运行资源目录 %q: %w", dir, err)
		}
		return nil
	}
	if err := mkdir0555(mountspec.OptMountPath); err != nil {
		return nil, err
	}
	if err := mkdir0555(mountspec.RunMountPath); err != nil {
		return nil, err
	}
	for _, subdir := range coreResourceSubdirs {
		dest := mountspec.OptMountPath + "/" + subdir
		if err := mkdir0555(dest); err != nil {
			return nil, err
		}
		source, err := r.openCoreDentryLocked(ctx, "/opt/"+subdir)
		if err != nil {
			return nil, fmt.Errorf("查找核心运行资源 %q: %w", "/opt/"+subdir, err)
		}
		err = r.connectReadOnlyDentry(ctx, root, source, dest)
		source.DecRef(ctx)
		if err != nil {
			return nil, fmt.Errorf("挂载核心运行资源 %q: %w", dest, err)
		}
	}
	for _, feat := range r.enabledFeatureImages(spec, isRoot) {
		imageName := mountspec.FeatureImageName(feat.featureName)
		dest := mountspec.OptMountPath + "/" + feat.mountSubdir
		if err := mkdir0555(dest); err != nil {
			return nil, err
		}
		imgMnt, err := r.ensureErofsMountLocked(imageName)
		if err != nil {
			return nil, fmt.Errorf("挂载特征运行资源 %q: %w", imageName, err)
		}
		source := vfs.MakeVirtualDentry(imgMnt, imgMnt.Root())
		if err := r.connectReadOnlyDentry(ctx, root, source, dest); err != nil {
			return nil, fmt.Errorf("连接特征运行资源 %q 到 %q: %w", imageName, dest, err)
		}
	}
	fontsOn, err := fontsEnabled(spec)
	if err != nil {
		return nil, err
	}
	if fontsOn {
		if err := r.mountFontsLocked(ctx, root, mkdir0555); err != nil {
			return nil, err
		}
	}
	caCertsOn, err := caCertsEnabled(spec)
	if err != nil {
		return nil, err
	}
	if caCertsOn {
		if err := r.mountCACertsLocked(ctx, mns, root, mkdir0555); err != nil {
			return nil, err
		}
	}
	return aslRootMnt, nil
}

func restoreResourceMounts(k *kernel.Kernel, creds *auth.Credentials, mns *vfs.MountNamespace) (coreSubmounts, featureMounts map[string]*vfs.Mount, err error) {
	ctx := k.SupervisorContext()
	vfsObj := k.VFS()
	mnsRoot := mns.Root(ctx)
	defer mnsRoot.DecRef(ctx)

	coreSubmounts = make(map[string]*vfs.Mount, len(coreResourceSubdirs))
	featureMounts = make(map[string]*vfs.Mount)
	cleanup := func() {
		for _, m := range coreSubmounts {
			m.DecRef(ctx)
		}
		for _, m := range featureMounts {
			m.DecRef(ctx)
		}
	}

	for _, subdir := range coreResourceSubdirs {
		mountPath := mountspec.OptMountPath + "/" + subdir
		vd, err := vfsObj.GetDentryAt(ctx, creds, &vfs.PathOperation{
			Root:  mnsRoot,
			Start: mnsRoot,
			Path:  fspath.Parse(mountPath),
		}, &vfs.GetDentryOptions{})
		if err != nil {
			cleanup()
			return nil, nil, fmt.Errorf("boot: 恢复运行资源挂载 %q: %w", mountPath, err)
		}
		if fsName := vd.Mount().Filesystem().FilesystemType().Name(); fsName != erofs.Name {
			vd.DecRef(ctx)
			cleanup()
			return nil, nil, fmt.Errorf("boot: 运行资源挂载 %q 文件系统类型异常: %q", mountPath, fsName)
		}
		coreSubmounts[subdir] = vfsObj.NewDisconnectedMount(vd.Mount().Filesystem(), vd.Dentry(), &vfs.MountOptions{ReadOnly: true})
		vd.DecRef(ctx)
	}

	for _, feat := range knownFeatureImages {
		mountPath := mountspec.OptMountPath + "/" + feat.mountSubdir
		vd, err := vfsObj.GetDentryAt(ctx, creds, &vfs.PathOperation{
			Root:  mnsRoot,
			Start: mnsRoot,
			Path:  fspath.Parse(mountPath),
		}, &vfs.GetDentryOptions{})
		if err != nil {
			if linuxerr.Equals(linuxerr.ENOENT, err) {
				continue
			}
			cleanup()
			return nil, nil, fmt.Errorf("boot: 恢复特征资源挂载 %q: %w", mountPath, err)
		}
		if vd.Mount().Filesystem().FilesystemType().Name() == erofs.Name {
			imageName := mountspec.FeatureImageName(feat.featureName)
			featureMounts[imageName] = vfsObj.NewDisconnectedMount(vd.Mount().Filesystem(), vd.Dentry(), &vfs.MountOptions{ReadOnly: true})
		}
		vd.DecRef(ctx)
	}
	return coreSubmounts, featureMounts, nil
}

func (r *Runtime) isResourceSource(source string) bool {
	root := mountspec.SourcePath(r.dataDir)
	clean := path.Clean(source)
	return clean == root || strings.HasPrefix(clean, root+"/")
}

func (r *Runtime) bindResourceLocked(namespace *vfs.MountNamespace, sourcePath, destination string) error {
	root := mountspec.SourcePath(r.dataDir)
	clean := path.Clean(sourcePath)
	rel := "/"
	if clean != root {
		suffix, ok := strings.CutPrefix(clean, root+"/")
		if !ok {
			return fmt.Errorf("boot: 非法运行资源路径 %q", sourcePath)
		}
		rel = "/" + suffix
	}
	ctx := r.Kernel.SupervisorContext()
	source, err := r.openCoreDentryLocked(ctx, rel)
	if err != nil {
		return fmt.Errorf("boot: 查找运行资源 %q: %w", sourcePath, err)
	}
	defer source.DecRef(ctx)
	namespaceRoot := namespace.Root(ctx)
	defer namespaceRoot.DecRef(ctx)
	return r.connectReadOnlyDentry(ctx, namespaceRoot, source, destination)
}
