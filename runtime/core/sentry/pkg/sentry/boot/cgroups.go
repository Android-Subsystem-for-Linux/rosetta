//go:build linux || android

package boot

import (
	"fmt"
	"path"
	"strconv"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func hasCgroupMount(spec *specs.Spec) bool {
	if spec == nil {
		return false
	}
	for _, mount := range spec.Mounts {
		if mount.Type == "cgroup" {
			return true
		}
	}
	return false
}

func (r *Runtime) mountCgroupsFor(mns *vfs.MountNamespace, mount specs.Mount, id string, spec *specs.Spec) (resultErr error) {
	if r.Kernel.GetCgroupMount(string(kernel.CgroupCtrls[0])) == nil {
		if err := r.initCgroups(spec); err != nil {
			return err
		}
	}
	if err := r.ensureMountTarget(mns, mount.Destination); err != nil {
		return err
	}
	ctx := r.Kernel.SupervisorContext()
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	ctx = vfs.WithRoot(vfs.WithMountNamespace(ctx, mns), root)
	fs := r.Kernel.VFS()
	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(mount.Destination)}
	parent, err := fs.MountAt(ctx, r.RootCreds, "cgroup", target, tmpfs.Name,
		&vfs.MountOptions{GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true}})
	if err != nil {
		return err
	}
	defer func() {
		if readOnly(mount.Options) {
			if err := fs.SetMountReadOnly(parent, true); err != nil && resultErr == nil {
				resultErr = err
			}
		}
	}()
	for _, ctrl := range kernel.CgroupCtrls {
		controller := r.Kernel.GetCgroupMount(string(ctrl))
		if controller == nil {
			return fmt.Errorf("boot: cgroup %s is not initialized", ctrl)
		}
		controllerRoot := vfs.MakeVirtualDentry(controller.Mount, controller.Root)
		source := &vfs.PathOperation{Root: controllerRoot, Start: controllerRoot, Path: fspath.Parse(id)}
		if err := fs.MkdirAt(ctx, r.RootCreds, source, &vfs.MkdirOptions{Mode: 0o755}); err != nil && !linuxerr.Equals(linuxerr.EEXIST, err) {
			return fmt.Errorf("boot: create container cgroup %s: %w", ctrl, err)
		}
		destination := path.Join(mount.Destination, string(ctrl))
		if err := r.ensureMountTarget(mns, destination); err != nil {
			return err
		}
		target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(destination)}
		if err := fs.BindAt(ctx, r.RootCreds, source, target, false); err != nil {
			return fmt.Errorf("boot: bind cgroup %s: %w", ctrl, err)
		}
	}
	return r.applyInitialCgroupControlsLocked(id, spec)
}

// applyInitialCgroupControlsLocked configures per-container controls that
// cgroupfs does not populate from root DefaultControlValues (pids.max is only
// present on child cgroups, cpuset initializes from host core count, and
// subcontainers may carry distinct CPU or memory limits).
func (r *Runtime) applyInitialCgroupControlsLocked(id string, spec *specs.Spec) error {
	if spec.Linux == nil || spec.Linux.Resources == nil {
		return nil
	}
	groupPath := "/" + id
	resources := spec.Linux.Resources
	if resources.Pids != nil && resources.Pids.Limit != nil && *resources.Pids.Limit > 0 {
		if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerPIDs), groupPath, "pids.max", strconv.FormatInt(*resources.Pids.Limit, 10)); err != nil {
			return err
		}
	}
	if cpu := resources.CPU; cpu != nil {
		if id != r.ID {
			if cpu.Shares != nil && *cpu.Shares > 0 {
				if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerCPU), groupPath, "cpu.shares", strconv.FormatUint(*cpu.Shares, 10)); err != nil {
					return err
				}
			}
			if cpu.Quota != nil && *cpu.Quota > 0 {
				if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerCPU), groupPath, "cpu.cfs_quota_us", strconv.FormatInt(*cpu.Quota, 10)); err != nil {
					return err
				}
			}
			if cpu.Period != nil && *cpu.Period > 0 {
				if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerCPU), groupPath, "cpu.cfs_period_us", strconv.FormatUint(*cpu.Period, 10)); err != nil {
					return err
				}
			}
		}
		if cpu.Cpus != "" {
			if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerCPUSet), groupPath, "cpuset.cpus", cpu.Cpus); err != nil {
				return err
			}
		}
		if cpu.Mems != "" {
			if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerCPUSet), groupPath, "cpuset.mems", cpu.Mems); err != nil {
				return err
			}
		}
	}
	if mem := resources.Memory; mem != nil && id != r.ID {
		if mem.Limit != nil && *mem.Limit > 0 {
			if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerMemory), groupPath, "memory.limit_in_bytes", strconv.FormatInt(*mem.Limit, 10)); err != nil {
				return err
			}
		}
		if mem.Reservation != nil && *mem.Reservation > 0 {
			if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerMemory), groupPath, "memory.soft_limit_in_bytes", strconv.FormatInt(*mem.Reservation, 10)); err != nil {
				return err
			}
		}
	}
	return nil
}

func (r *Runtime) initialCgroups() (map[kernel.Cgroup]struct{}, error) {
	return r.initialCgroupsFor(r.ID, r.Spec)
}

func (r *Runtime) initialCgroupsFor(id string, spec *specs.Spec) (map[kernel.Cgroup]struct{}, error) {
	if !hasCgroupMount(spec) || r.Kernel.GetCgroupMount(string(kernel.CgroupCtrls[0])) == nil {
		return nil, nil
	}
	groups := make(map[kernel.Cgroup]struct{}, len(kernel.CgroupCtrls))
	for _, ctrl := range kernel.CgroupCtrls {
		group, err := r.Kernel.CgroupRegistry().FindCgroup(r.Kernel.SupervisorContext(), ctrl, "/"+id)
		if err != nil {
			return nil, fmt.Errorf("boot: find container cgroup %s: %w", ctrl, err)
		}
		groups[group] = struct{}{}
	}
	return groups, nil
}
