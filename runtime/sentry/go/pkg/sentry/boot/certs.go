//go:build linux || android

package boot

import (
	"bytes"
	"encoding/pem"
	"fmt"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

const (
	caCertsAnnotation   = "dev.asl.ca-certs"
	guestSSLCertFileEnv = "SSL_CERT_FILE=" + mountspec.CACertsFilePath
	caCertsFileName     = "ca-certificates.crt"
	caCertsTempFileName = ".ca-certificates.crt.tmp"
)

// caCertsEnabled reports whether the container requests the read-only host CA
// bundle at /mnt/asl/run/ssl/ca-certificates.crt. Defaults to false.
func caCertsEnabled(spec *specs.Spec) (bool, error) {
	if spec == nil {
		return false, nil
	}
	raw, ok := spec.Annotations[caCertsAnnotation]
	if !ok {
		return false, nil
	}
	switch raw {
	case "true":
		return true, nil
	case "false":
		return false, nil
	default:
		return false, fmt.Errorf("boot: %s must be \"true\" or \"false\", got %q", caCertsAnnotation, raw)
	}
}

// ValidateCACertsPEM verifies that raw contains a valid X.509 CERTIFICATE PEM block.
func ValidateCACertsPEM(raw []byte) error {
	block, _ := pem.Decode(raw)
	if block == nil || block.Type != "CERTIFICATE" || len(block.Bytes) == 0 {
		return fmt.Errorf("boot: %s 需要有效的宿主机 X.509 PEM 证书束", caCertsAnnotation)
	}
	return nil
}

func cloneValidatedCACertsPEM(required bool, raw []byte) ([]byte, error) {
	if !required && len(raw) == 0 {
		return nil, nil
	}
	if err := ValidateCACertsPEM(raw); err != nil {
		return nil, err
	}
	return bytes.Clone(raw), nil
}

// writeCACertsToMount atomically writes pemData into mnt as /ca-certificates.crt
// (mode 0444) via temp-file + RenameAt. mns must be non-nil because gVisor's
// tmpfs.UnlinkAt and tmpfs.RenameAt dereference MountNamespaceFromContext(ctx).
func writeCACertsToMount(
	ctx context.Context,
	k *kernel.Kernel,
	creds *auth.Credentials,
	mns *vfs.MountNamespace,
	mnt *vfs.Mount,
	pemData []byte,
) error {
	mnsCtx := vfs.WithMountNamespace(ctx, mns)
	vfsObj := k.VFS()
	mntRoot := vfs.MakeVirtualDentry(mnt, mnt.Root())
	tmpPop := &vfs.PathOperation{
		Root:  mntRoot,
		Start: mntRoot,
		Path:  fspath.Parse("/" + caCertsTempFileName),
	}
	if err := vfsObj.UnlinkAt(mnsCtx, creds, tmpPop); err != nil && !linuxerr.Equals(linuxerr.ENOENT, err) {
		return fmt.Errorf("boot: 清理残留临时 CA 文件: %w", err)
	}
	fd, err := vfsObj.OpenAt(mnsCtx, creds, tmpPop, &vfs.OpenOptions{
		Flags: linux.O_WRONLY | linux.O_CREAT | linux.O_EXCL | linux.O_NOFOLLOW,
		Mode:  0o444,
	})
	if err != nil {
		return fmt.Errorf("boot: 创建临时 CA 证书文件: %w", err)
	}
	writeErr := writeAllVFS(mnsCtx, fd, bytes.NewReader(pemData))
	fd.DecRef(mnsCtx)
	if writeErr != nil {
		_ = vfsObj.UnlinkAt(mnsCtx, creds, tmpPop)
		return fmt.Errorf("boot: 写入临时 CA 证书文件: %w", writeErr)
	}
	dstPop := &vfs.PathOperation{
		Root:  mntRoot,
		Start: mntRoot,
		Path:  fspath.Parse("/" + caCertsFileName),
	}
	if err := vfsObj.RenameAt(mnsCtx, creds, tmpPop, dstPop, &vfs.RenameOptions{}); err != nil {
		_ = vfsObj.UnlinkAt(mnsCtx, creds, tmpPop)
		return fmt.Errorf("boot: 原子替换 CA 证书文件: %w", err)
	}
	return nil
}

func replaceCACertsInDentry(
	ctx context.Context,
	k *kernel.Kernel,
	creds *auth.Credentials,
	mns *vfs.MountNamespace,
	existing vfs.VirtualDentry,
	pemData []byte,
) error {
	tmpMnt := k.VFS().NewDisconnectedMount(
		existing.Mount().Filesystem(),
		existing.Dentry(),
		&vfs.MountOptions{ReadOnly: false},
	)
	defer tmpMnt.DecRef(ctx)
	return writeCACertsToMount(ctx, k, creds, mns, tmpMnt, pemData)
}

func lookupCACertsMount(
	ctx context.Context,
	vfsObj *vfs.VirtualFilesystem,
	creds *auth.Credentials,
	mns *vfs.MountNamespace,
) (vfs.VirtualDentry, error) {
	mnsRoot := mns.Root(ctx)
	defer mnsRoot.DecRef(ctx)
	aslVD, err := vfsObj.GetDentryAt(ctx, creds, &vfs.PathOperation{
		Root:  mnsRoot,
		Start: mnsRoot,
		Path:  fspath.Parse(mountspec.MountPath),
	}, &vfs.GetDentryOptions{})
	if err != nil {
		return vfs.VirtualDentry{}, fmt.Errorf("boot: 查找 %q: %w", mountspec.MountPath, err)
	}
	defer aslVD.DecRef(ctx)

	sslVD, err := vfsObj.GetDentryAt(ctx, creds, &vfs.PathOperation{
		Root:  mnsRoot,
		Start: mnsRoot,
		Path:  fspath.Parse(mountspec.SSLRunMount),
	}, &vfs.GetDentryOptions{})
	if err != nil {
		return vfs.VirtualDentry{}, fmt.Errorf("boot: 查找 %q: %w", mountspec.SSLRunMount, err)
	}
	fsType := sslVD.Mount().Filesystem().FilesystemType().Name()
	ro := sslVD.Mount().ReadOnly()
	isMountRoot := sslVD.Dentry() == sslVD.Mount().Root()
	sameAsRoot := sslVD.Mount() == aslVD.Mount()
	if fsType != tmpfs.Name || !ro || !isMountRoot || sameAsRoot {
		sslVD.DecRef(ctx)
		return vfs.VirtualDentry{}, fmt.Errorf(
			"boot: %q 挂载异常（fs=%q ro=%t root=%t sameAsRoot=%t）",
			mountspec.SSLRunMount, fsType, ro, isMountRoot, sameAsRoot,
		)
	}
	return sslVD, nil
}

func (r *Runtime) findMountedCACertsLocked(ctx context.Context) (*vfs.MountNamespace, vfs.VirtualDentry, error) {
	vfsObj := r.Kernel.VFS()
	if r.caCertsEnabled && r.rootMount != nil {
		vd, err := lookupCACertsMount(ctx, vfsObj, r.RootCreds, r.rootMount)
		if err != nil {
			return nil, vfs.VirtualDentry{}, err
		}
		return r.rootMount, vd, nil
	}
	for _, sub := range r.subs {
		if !sub.caCertsEnabled || sub.rootMount == nil {
			continue
		}
		vd, err := lookupCACertsMount(ctx, vfsObj, r.RootCreds, sub.rootMount)
		if err != nil {
			return nil, vfs.VirtualDentry{}, err
		}
		return sub.rootMount, vd, nil
	}
	return nil, vfs.VirtualDentry{}, nil
}

func (r *Runtime) mountCACertsLocked(
	ctx context.Context,
	mns *vfs.MountNamespace,
	root vfs.VirtualDentry,
	mkdir0555 func(string) error,
) error {
	if err := mkdir0555(mountspec.SSLRunMount); err != nil {
		return err
	}
	_, existing, err := r.findMountedCACertsLocked(ctx)
	if err != nil {
		return err
	}
	if existing.Ok() {
		defer existing.DecRef(ctx)
		if err := r.connectReadOnlyDentry(ctx, root, existing, mountspec.SSLRunMount); err != nil {
			return fmt.Errorf("连接宿主机 CA 证书目录到 %q: %w", mountspec.SSLRunMount, err)
		}
		return nil
	}
	if err := ValidateCACertsPEM(r.caCertsPEM); err != nil {
		return err
	}
	tmpMnt, err := r.Kernel.VFS().MountDisconnected(
		ctx,
		r.RootCreds,
		"tmpfs",
		tmpfs.Name,
		&vfs.MountOptions{
			GetFilesystemOptions: vfs.GetFilesystemOptions{
				InternalMount: true,
				Data:          "mode=0555",
				InternalData:  tmpfs.FilesystemOpts{DisableDefaultSizeLimit: true},
			},
		},
	)
	if err != nil {
		return fmt.Errorf("创建 CA 证书 tmpfs: %w", err)
	}
	defer tmpMnt.DecRef(ctx)
	if err := writeCACertsToMount(ctx, r.Kernel, r.RootCreds, mns, tmpMnt, r.caCertsPEM); err != nil {
		return err
	}
	source := vfs.MakeVirtualDentry(tmpMnt, tmpMnt.Root())
	if err := r.connectReadOnlyDentry(ctx, root, source, mountspec.SSLRunMount); err != nil {
		return fmt.Errorf("挂载宿主机 CA 证书目录到 %q: %w", mountspec.SSLRunMount, err)
	}
	return nil
}

// UpdateCACerts atomically refreshes the shared read-only /mnt/asl/run/ssl
// CA bundle across all live CA-enabled containers and records the latest PEM
// for future CA-enabled containers or subcontainers.
func (r *Runtime) UpdateCACerts(pemData []byte) error {
	if err := ValidateCACertsPEM(pemData); err != nil {
		return err
	}
	cloned := bytes.Clone(pemData)
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.closed.Load() || r.Kernel == nil {
		return nil
	}
	if bytes.Equal(r.caCertsPEM, cloned) {
		return nil
	}
	ctx := r.Kernel.SupervisorContext()
	mns, existing, err := r.findMountedCACertsLocked(ctx)
	if err != nil {
		return err
	}
	if existing.Ok() {
		defer existing.DecRef(ctx)
		if err := replaceCACertsInDentry(ctx, r.Kernel, r.RootCreds, mns, existing, cloned); err != nil {
			return err
		}
	}
	r.caCertsPEM = cloned
	return nil
}

func refreshRestoredCACerts(
	k *kernel.Kernel,
	creds *auth.Credentials,
	mns *vfs.MountNamespace,
	pemData []byte,
) error {
	if err := ValidateCACertsPEM(pemData); err != nil {
		return err
	}
	ctx := k.SupervisorContext()
	existing, err := lookupCACertsMount(ctx, k.VFS(), creds, mns)
	if err != nil {
		return err
	}
	defer existing.DecRef(ctx)
	return replaceCACertsInDentry(ctx, k, creds, mns, existing, pemData)
}
