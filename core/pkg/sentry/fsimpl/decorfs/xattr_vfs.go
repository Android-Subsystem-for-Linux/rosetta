//go:build linux || android

package decorfs

import (
	"strings"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func (d *dentry) listXattr(ctx context.Context, size uint64) ([]string, error) {
	if d.inode.isSynthetic() {
		return nil, nil
	}
	d.inode.metadataMu.Lock()
	defer d.inode.metadataMu.Unlock()
	names, err := d.inode.host.file.ListXattr(0)
	if err != nil {
		return nil, err
	}
	return d.visibleHostXattrs(ctx, names, size)
}

func (d *dentry) visibleHostXattrs(ctx context.Context, names []string, size uint64) ([]string, error) {
	kept := make([]string, 0, len(names))
	var length uint64
	for _, name := range names {
		if strings.HasPrefix(name, linux.XATTR_TRUSTED_PREFIX) && !auth.CredentialsFromContext(ctx).HasRootCapability(linux.CAP_SYS_ADMIN) {
			continue
		}
		kept = append(kept, name)
		length += uint64(len(name) + 1)
	}
	if size != 0 && length > size {
		return nil, linuxerr.ERANGE
	}
	return kept, nil
}

func (d *dentry) fixupHostXattr(creds *auth.Credentials, opts *vfs.GetXattrOptions, value string) (string, error) {
	if opts.Name == linux.XATTR_SECURITY_CAPABILITY {
		var err error
		value, err = auth.FixupVfsCapDataOnGet(creds, value)
		if err != nil {
			return "", err
		}
	}
	if opts.Size != 0 && uint64(len(value)) > opts.Size {
		return "", linuxerr.ERANGE
	}
	return value, nil
}

func (d *dentry) getXattr(ctx context.Context, creds *auth.Credentials, opts *vfs.GetXattrOptions) (string, error) {
	if d.inode.isSynthetic() {
		return "", linuxerr.ENODATA
	}
	d.inode.metadataMu.Lock()
	defer d.inode.metadataMu.Unlock()
	if err := d.inode.host.updateMetadataLocked(noHandle); err != nil {
		return "", err
	}
	if err := d.checkXattrPermissions(creds, opts.Name, vfs.MayRead); err != nil {
		return "", err
	}
	size := opts.Size
	if opts.Name == linux.XATTR_SECURITY_CAPABILITY {
		size = 0 // The namespace-adjusted value determines the returned size.
	}
	value, err := d.inode.host.file.GetXattr(opts.Name, size)
	if err != nil {
		return "", err
	}
	return d.fixupHostXattr(creds, opts, value)
}

func (d *dentry) setXattr(ctx context.Context, creds *auth.Credentials, opts *vfs.SetXattrOptions) error {
	if d.inode.isSynthetic() {
		return linuxerr.EPERM
	}
	d.inode.metadataMu.Lock()
	defer d.inode.metadataMu.Unlock()
	if err := d.inode.host.updateMetadataLocked(noHandle); err != nil {
		return err
	}
	if err := d.checkXattrPermissions(creds, opts.Name, vfs.MayWrite); err != nil {
		return err
	}
	if opts.Name == linux.XATTR_SECURITY_CAPABILITY {
		copy := *opts
		var err error
		copy.Value, err = auth.FixupVfsCapDataOnSet(creds, opts.Value, auth.KUID(d.inode.uid.RacyLoad()), auth.KGID(d.inode.gid.RacyLoad()))
		if err != nil {
			return err
		}
		opts = &copy
	}
	return d.inode.host.file.SetXattr(opts.Name, opts.Value, opts.Flags)
}

func (d *dentry) removeXattr(ctx context.Context, creds *auth.Credentials, name string) error {
	if d.inode.isSynthetic() {
		return linuxerr.EPERM
	}
	d.inode.metadataMu.Lock()
	defer d.inode.metadataMu.Unlock()
	if err := d.inode.host.updateMetadataLocked(noHandle); err != nil {
		return err
	}
	if err := d.checkXattrPermissions(creds, name, vfs.MayWrite); err != nil {
		return err
	}
	return d.inode.host.file.RemoveXattr(name)
}
