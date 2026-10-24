//go:build linux || android

package appfs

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
	if d.inode.cachedMetadataAuthoritative() {
		if names, cached := d.inode.xattrCache.getList(); cached {
			return d.visibleHostXattrs(ctx, names, size)
		}
	}
	names, err := d.listXattrImpl(ctx, size)
	if err != nil {
		return nil, err
	}
	if d.inode.cachedMetadataAuthoritative() {
		d.inode.xattrCache.setList(names)
	}
	return d.visibleHostXattrs(ctx, names, size)
}

func (d *dentry) visibleHostXattrs(ctx context.Context, names []string, size uint64) ([]string, error) {
	file := d.inode.backendFile()
	if file == nil {
		return names, nil
	}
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
	if d.inode.backendFile() == nil {
		return value, nil
	}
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
	if err := d.refreshHostMetadataLocked(ctx); err != nil {
		return "", err
	}
	if err := d.checkXattrPermissions(creds, opts.Name, vfs.MayRead); err != nil {
		return "", err
	}
	cache := d.inode.cachedMetadataAuthoritative() && !(d.inode.backendFile() != nil && opts.Name == linux.XATTR_SECURITY_CAPABILITY)
	if cache {
		if val, negative, ok := d.inode.xattrCache.get(opts.Name); ok {
			if negative {
				return "", linuxerr.ENODATA
			}
			return d.fixupHostXattr(creds, opts, val)
		}
	}
	val, err := d.getXattrImpl(ctx, opts)
	if err != nil {
		if cache && linuxerr.Equals(linuxerr.ENODATA, err) {
			d.inode.xattrCache.addNegative(opts.Name)
		}
		return "", err
	}
	if cache {
		d.inode.xattrCache.add(opts.Name, val)
	}
	return d.fixupHostXattr(creds, opts, val)
}

func (d *dentry) setXattr(ctx context.Context, creds *auth.Credentials, opts *vfs.SetXattrOptions) error {
	if d.inode.isSynthetic() {
		return linuxerr.EPERM
	}
	d.inode.metadataMu.Lock()
	defer d.inode.metadataMu.Unlock()
	if err := d.refreshHostMetadataLocked(ctx); err != nil {
		return err
	}
	if err := d.checkXattrPermissions(creds, opts.Name, vfs.MayWrite); err != nil {
		return err
	}
	if d.inode.backendFile() != nil && opts.Name == linux.XATTR_SECURITY_CAPABILITY {
		copy := *opts
		var err error
		copy.Value, err = auth.FixupVfsCapDataOnSet(creds, opts.Value, auth.KUID(d.inode.uid.RacyLoad()), auth.KGID(d.inode.gid.RacyLoad()))
		if err != nil {
			return err
		}
		opts = &copy
	}
	if err := d.setXattrImpl(ctx, opts); err != nil {
		return err
	}
	if d.inode.cachedMetadataAuthoritative() {
		d.inode.xattrCache.add(opts.Name, opts.Value)
	}
	return nil
}

func (d *dentry) removeXattr(ctx context.Context, creds *auth.Credentials, name string) error {
	if d.inode.isSynthetic() {
		return linuxerr.EPERM
	}
	d.inode.metadataMu.Lock()
	defer d.inode.metadataMu.Unlock()
	if err := d.refreshHostMetadataLocked(ctx); err != nil {
		return err
	}
	if err := d.checkXattrPermissions(creds, name, vfs.MayWrite); err != nil {
		return err
	}
	if err := d.removeXattrImpl(ctx, name); err != nil {
		return err
	}
	if d.inode.cachedMetadataAuthoritative() {
		d.inode.xattrCache.addNegative(name)
	}
	return nil
}

// Preconditions:
//   - !d.inode.isSynthetic().
//   - d.isRegularFile() || d.isDir().
//   - fs.renameMu is locked.
