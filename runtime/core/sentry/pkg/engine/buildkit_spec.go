package engine

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"os"
	"path"
	"path/filepath"
	"slices"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/engine/internal/layer"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/sentry/gateway"
	"github.com/containerd/containerd/v2/core/mount"
	containerdoci "github.com/containerd/containerd/v2/pkg/oci"
	"github.com/containerd/continuity/fs"
	"github.com/containerd/errdefs"
	"github.com/moby/buildkit/executor"
	"github.com/moby/buildkit/executor/oci"
	"github.com/moby/buildkit/util/network"
	"github.com/moby/buildkit/util/system"
	"github.com/moby/sys/user"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func (e *buildkitExecutor) prepareStepFiles(id string, meta executor.Meta) (stepDir, resolvPath, hostsPath string, err error) {
	stepDir = filepath.Join(e.root, id)
	if err := os.MkdirAll(stepDir, 0o700); err != nil {
		return "", "", "", err
	}
	defer func() {
		if err != nil {
			_ = os.RemoveAll(stepDir)
		}
	}()

	resolvPath = filepath.Join(stepDir, "resolv.conf")
	if err := os.WriteFile(resolvPath, buildResolvConf(e.dnsConfig), 0o644); err != nil {
		return "", "", "", err
	}
	hostsPath = filepath.Join(stepDir, "hosts")
	if err := os.WriteFile(hostsPath, buildHostsFile(meta.Hostname, meta.ExtraHosts), 0o644); err != nil {
		return "", "", "", err
	}
	return stepDir, resolvPath, hostsPath, nil
}

func buildResolvConf(cfg *oci.DNSConfig) []byte {
	if cfg == nil || (len(cfg.Nameservers) == 0 && len(cfg.SearchDomains) == 0 && len(cfg.Options) == 0) {
		return gateway.ResolvConf()
	}
	var buf bytes.Buffer
	for _, ns := range cfg.Nameservers {
		fmt.Fprintf(&buf, "nameserver %s\n", ns)
	}
	if len(cfg.SearchDomains) > 0 {
		fmt.Fprintf(&buf, "search %s\n", strings.Join(cfg.SearchDomains, " "))
	}
	if len(cfg.Options) > 0 {
		fmt.Fprintf(&buf, "options %s\n", strings.Join(cfg.Options, " "))
	}
	if buf.Len() == 0 {
		return gateway.ResolvConf()
	}
	return buf.Bytes()
}

func buildHostsFile(hostname string, extra []executor.HostIP) []byte {
	if hostname == "" {
		hostname = "buildkitsandbox"
	}
	var buf bytes.Buffer
	fmt.Fprintf(&buf, "127.0.0.1\tlocalhost %s\n", hostname)
	buf.WriteString("::1\tlocalhost ip6-localhost ip6-loopback\n")
	for _, h := range extra {
		if h.IP != nil && h.Host != "" {
			fmt.Fprintf(&buf, "%s\t%s\n", h.IP.String(), h.Host)
		}
	}
	return buf.Bytes()
}

func (e *buildkitExecutor) buildSpec(
	ctx context.Context,
	id, stepDir, resolvConf, hostsFile string,
	ns network.Namespace,
	mounts []executor.Mount,
	meta executor.Meta,
	specUser specs.User,
) (*specs.Spec, func(), error) {
	opts := []containerdoci.SpecOpts{oci.WithUIDGID(specUser.UID, specUser.GID, specUser.AdditionalGids)}
	if meta.ReadonlyRootFS {
		opts = append(opts, containerdoci.WithRootFSReadonly())
	}
	spec, releaseSpec, err := oci.GenerateSpec(ctx, meta, nil, id, resolvConf, hostsFile, ns, "", oci.ProcessSandbox, nil, "", false, "", nil, opts...)
	if err != nil {
		return nil, nil, err
	}
	spec.Process.Terminal = meta.Tty

	var releasers []func()
	if releaseSpec != nil {
		releasers = append(releasers, releaseSpec)
	}
	releaseAll := func() {
		for _, fn := range slices.Backward(releasers) {
			fn()
		}
	}

	for idx, m := range mounts {
		if m.Src == nil {
			releaseAll()
			return nil, nil, fmt.Errorf("mount %s has no source", m.Dest)
		}
		mountable, err := m.Src.Mount(ctx, m.Readonly)
		if err != nil {
			releaseAll()
			return nil, nil, fmt.Errorf("mounting %s: %w", m.Dest, err)
		}
		ms, release, err := mountable.Mount()
		if err != nil {
			releaseAll()
			return nil, nil, fmt.Errorf("mounting %s: %w", m.Dest, err)
		}
		if release != nil {
			releasers = append(releasers, func() { _ = release() })
		}
		for _, mt := range ms {
			specMount, err := e.convertExtraMount(ctx, stepDir, idx, m, mt)
			if err != nil {
				releaseAll()
				return nil, nil, err
			}
			spec.Mounts = append(spec.Mounts, specMount)
		}
	}
	spec.Mounts = dedupSpecMounts(spec.Mounts)
	return spec, releaseAll, nil
}

// dedupSpecMounts keeps the last mount targeting each destination while
// preserving relative order, matching BuildKit's oci.dedupMounts behavior.
func dedupSpecMounts(mounts []specs.Mount) []specs.Mount {
	last := make(map[string]int, len(mounts))
	for i, m := range mounts {
		last[path.Clean(m.Destination)] = i
	}
	out := make([]specs.Mount, 0, len(last))
	for i, m := range mounts {
		if last[path.Clean(m.Destination)] == i {
			out = append(out, m)
		}
	}
	return out
}

func (e *buildkitExecutor) convertExtraMount(ctx context.Context, stepDir string, idx int, m executor.Mount, mt mount.Mount) (specs.Mount, error) {
	dest := system.GetAbsolutePath(m.Dest)
	switch mt.Type {
	case "tmpfs":
		return specs.Mount{Destination: dest, Type: "tmpfs", Source: mt.Source, Options: mt.Options}, nil
	case "bind", "rbind":
		src := mt.Source
		if sel := path.Clean("/" + m.Selector); sel != "/" {
			var err error
			src, err = fs.RootPath(mt.Source, sel)
			if err != nil {
				return specs.Mount{}, fmt.Errorf("resolving selector %q in %s: %w", m.Selector, m.Dest, err)
			}
		}
		opts := append([]string(nil), mt.Options...)
		if m.Readonly && !slices.Contains(opts, "ro") {
			opts = append(opts, "ro")
		}
		return specs.Mount{Destination: dest, Type: "bind", Source: src, Options: opts}, nil
	case "overlay":
		if !m.Readonly {
			return specs.Mount{}, fmt.Errorf("writable multi-layer mount at %s: %w", m.Dest, errdefs.ErrNotImplemented)
		}
		stageDir := filepath.Join(stepDir, fmt.Sprintf("mnt-%d", idx))
		if err := os.MkdirAll(stageDir, 0o755); err != nil {
			return specs.Mount{}, err
		}
		stagedSource, err := e.materializeReadOnlyOverlay(ctx, mt, m.Selector, stageDir)
		if err != nil {
			return specs.Mount{}, err
		}
		return specs.Mount{Destination: dest, Type: "bind", Source: stagedSource, Options: []string{"rbind", "ro"}}, nil
	default:
		return specs.Mount{}, fmt.Errorf("unsupported buildkit mount type %q at %s: %w", mt.Type, m.Dest, errdefs.ErrNotImplemented)
	}
}

func (e *buildkitExecutor) materializeReadOnlyOverlay(ctx context.Context, mt mount.Mount, selector, stageDir string) (string, error) {
	srcLayers, err := mountLayers([]mount.Mount{mt})
	if err != nil {
		return "", err
	}
	srcView, err := layer.OpenView(e.host, srcLayers, false, nil)
	if err != nil {
		return "", err
	}
	defer srcView.Close()

	srcPath := path.Clean("/" + selector)
	info, err := srcView.StatRaw(srcPath, true)
	if err != nil {
		return "", fmt.Errorf("stat overlay selector %q: %w", selector, err)
	}

	dstView, err := layer.OpenView(e.host, []string{stageDir}, true, nil)
	if err != nil {
		return "", err
	}
	defer dstView.Close()

	if info.IsDir() {
		if err := dstView.CopyFrom(ctx, srcView, srcPath, "/", layer.CopyOptions{
			DirCopyContents: true,
			CreateDestPath:  true,
			FollowSymlink:   true,
		}); err != nil {
			return "", err
		}
		return stageDir, nil
	}
	if err := dstView.CopyFrom(ctx, srcView, srcPath, "/entry", layer.CopyOptions{
		CreateDestPath: true,
		FollowSymlink:  true,
	}); err != nil {
		return "", err
	}
	return filepath.Join(stageDir, "entry"), nil
}

func (e *buildkitExecutor) resolveUser(rootLayers []string, userSpec string) (specs.User, error) {
	if userSpec == "" {
		return specs.User{}, nil
	}
	v, err := layer.OpenView(e.host, rootLayers, false, nil)
	if err != nil {
		return specs.User{}, err
	}
	defer v.Close()

	var passwdR, groupR io.Reader
	if raw, err := v.ReadFile("/etc/passwd"); err == nil {
		passwdR = bytes.NewReader(raw)
	}
	if raw, err := v.ReadFile("/etc/group"); err == nil {
		groupR = bytes.NewReader(raw)
	}
	execUser, err := user.GetExecUser(userSpec, &user.ExecUser{}, passwdR, groupR)
	if err != nil {
		return specs.User{}, fmt.Errorf("resolving buildkit user %q: %w", userSpec, err)
	}
	sgids := make([]uint32, len(execUser.Sgids))
	for i, g := range execUser.Sgids {
		sgids[i] = uint32(g)
	}
	return specs.User{
		UID:            uint32(execUser.Uid),
		GID:            uint32(execUser.Gid),
		AdditionalGids: sgids,
	}, nil
}

func (e *buildkitExecutor) ensureCWD(rootLayers []string, cwd string, u specs.User) error {
	v, err := layer.OpenView(e.host, rootLayers, true, nil)
	if err != nil {
		return err
	}
	defer v.Close()
	if _, exists, err := v.StatRootfs(cwd); err != nil {
		return err
	} else if exists {
		return nil
	}
	return v.Mkdir(cwd, 0o755, true, &layer.Owner{UID: u.UID, GID: u.GID}, nil)
}
