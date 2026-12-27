package engine

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path"
	"path/filepath"
	"slices"
	"sync"
	"syscall"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	ctd "github.com/containerd/containerd/v2/client"
	"github.com/containerd/containerd/v2/core/mount"
	"github.com/containerd/containerd/v2/pkg/cio"
	"github.com/containerd/containerd/v2/pkg/namespaces"
	"github.com/moby/buildkit/executor"
	"github.com/moby/buildkit/executor/containerdexecutor"
	"github.com/moby/buildkit/executor/oci"
	resourcestypes "github.com/moby/buildkit/executor/resources/types"
	gatewayapi "github.com/moby/buildkit/frontend/gateway/pb"
	"github.com/moby/buildkit/identity"
	"github.com/moby/buildkit/solver/pb"
	"github.com/moby/buildkit/util/bklog"
	"github.com/moby/buildkit/util/iohelper"
	"github.com/moby/buildkit/util/network"
	"github.com/moby/moby/v2/daemon/builder"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"google.golang.org/grpc"
)

// buildkitExecutor implements BuildKit's executor.Executor on Android by
// driving Sentry containers through embedded containerd's tasks service with
// rootfs mounts passed directly (no host mount(2)).
type buildkitExecutor struct {
	client           *ctd.Client
	host             *decorfs.Host
	root             string
	namespace        string
	networkProviders map[pb.NetMode]network.Provider
	dnsConfig        *oci.DNSConfig

	mu      sync.Mutex
	running map[string]*buildkitContainer
}

type buildkitContainer struct {
	ready      chan struct{}
	readyOnce  sync.Once
	done       chan error
	rootLayers []string
}

func (c *buildkitContainer) markReady() {
	c.readyOnce.Do(func() {
		close(c.ready)
	})
}

func newBuildkitExecutor(files *decorfs.Host) builder.BuildkitExecutorFactory {
	return func(cfg builder.BuildkitExecutorConfig) (executor.Executor, error) {
		if err := os.MkdirAll(cfg.Root, 0o700); err != nil {
			return nil, fmt.Errorf("creating buildkit executor root %s: %w", cfg.Root, err)
		}
		opts := []ctd.Opt{
			ctd.WithDefaultNamespace(cfg.ContainerdNamespace),
			ctd.WithTimeout(60 * time.Second),
		}
		if cfg.ContainerdDialer != nil {
			opts = append(opts, ctd.WithExtraDialOpts([]grpc.DialOption{
				grpc.WithContextDialer(func(ctx context.Context, addr string) (net.Conn, error) {
					return cfg.ContainerdDialer(ctx, addr)
				}),
			}))
		}
		client, err := ctd.New(cfg.ContainerdAddr, opts...)
		if err != nil {
			return nil, fmt.Errorf("connecting buildkit executor to containerd: %w", err)
		}
		return &buildkitExecutor{
			client:           client,
			host:             files,
			root:             cfg.Root,
			namespace:        cfg.ContainerdNamespace,
			networkProviders: cfg.NetworkProviders,
			dnsConfig:        cfg.DNSConfig,
			running:          make(map[string]*buildkitContainer),
		}, nil
	}
}

func (e *buildkitExecutor) Run(ctx context.Context, id string, root executor.Mount, mounts []executor.Mount, process executor.ProcessInfo, started chan<- struct{}) (resourcestypes.Recorder, error) {
	if id == "" {
		id = identity.NewID()
	}
	if err := executor.ValidContainerID(id); err != nil {
		return nil, err
	}
	ctx = namespaces.WithNamespace(ctx, e.namespace)

	var startedOnce sync.Once
	signalStarted := func() {
		startedOnce.Do(func() {
			if started != nil {
				close(started)
			}
		})
	}
	state := &buildkitContainer{
		ready: make(chan struct{}),
		done:  make(chan error, 1),
	}
	e.mu.Lock()
	e.running[id] = state
	e.mu.Unlock()

	var runErr error
	defer func() {
		e.mu.Lock()
		delete(e.running, id)
		e.mu.Unlock()
		state.done <- runErr
		close(state.done)
		state.markReady()
		signalStarted()
	}()

	runErr = e.runStep(ctx, id, state, root, mounts, process, func() {
		state.markReady()
		signalStarted()
	})
	return nil, runErr
}

func (e *buildkitExecutor) runStep(
	ctx context.Context,
	id string,
	state *buildkitContainer,
	root executor.Mount,
	mounts []executor.Mount,
	process executor.ProcessInfo,
	onStarted func(),
) error {
	meta := process.Meta
	provider, ok := e.networkProviders[meta.NetMode]
	if !ok {
		return fmt.Errorf("unknown buildkit network mode %s", meta.NetMode)
	}
	rootMounts, rootLayers, releaseRoot, err := mountRoot(ctx, root, meta.ReadonlyRootFS)
	if err != nil {
		return err
	}
	defer releaseRoot()
	state.rootLayers = rootLayers

	specUser, err := e.resolveUser(rootLayers, meta.User)
	if err != nil {
		return err
	}
	if !meta.ReadonlyRootFS && meta.Cwd != "" && path.Clean("/"+meta.Cwd) != "/" {
		if err := e.ensureCWD(rootLayers, meta.Cwd, specUser); err != nil {
			return err
		}
	}

	stepDir, resolvConf, hostsFile, err := e.prepareStepFiles(id, meta)
	if err != nil {
		return err
	}
	defer func() { _ = e.host.RemoveAll(stepDir) }()

	ns, err := provider.New(ctx, meta.Hostname, network.NamespaceOptions{})
	if err != nil {
		return err
	}
	defer func() { _ = ns.Close() }()

	spec, releaseMounts, err := e.buildSpec(ctx, id, stepDir, resolvConf, hostsFile, ns, mounts, meta, specUser)
	if err != nil {
		return err
	}
	defer releaseMounts()

	return e.runContainer(ctx, id, spec, rootMounts, ns, process, onStarted)
}

func mountRoot(ctx context.Context, root executor.Mount, readonly bool) ([]mount.Mount, []string, func(), error) {
	if root.Src == nil {
		return nil, nil, nil, errors.New("buildkit root mount has no source")
	}
	mountable, err := root.Src.Mount(ctx, readonly)
	if err != nil {
		return nil, nil, nil, err
	}
	rootMounts, release, err := mountable.Mount()
	if err != nil {
		return nil, nil, nil, err
	}
	layers, err := mountLayers(rootMounts)
	if err != nil {
		if release != nil {
			_ = release()
		}
		return nil, nil, nil, err
	}
	return rootMounts, layers, func() {
		if release != nil {
			if err := release(); err != nil {
				bklog.G(ctx).WithError(err).Warn("releasing buildkit root mount")
			}
		}
	}, nil
}

func (e *buildkitExecutor) runContainer(
	ctx context.Context,
	id string,
	spec *specs.Spec,
	rootMounts []mount.Mount,
	ns network.Namespace,
	process executor.ProcessInfo,
	onStarted func(),
) (retErr error) {
	container, err := e.client.NewContainer(ctx, id, ctd.WithSpec(spec))
	if err != nil {
		return err
	}
	defer func() {
		if delErr := container.Delete(context.WithoutCancel(ctx)); delErr != nil && retErr == nil {
			retErr = fmt.Errorf("deleting buildkit container %s: %w", id, delErr)
		}
	}()

	task, err := container.NewTask(ctx, e.buildkitIO(process), ctd.WithRootFS(rootMounts))
	if err != nil {
		return err
	}
	defer func() {
		if _, delErr := task.Delete(context.WithoutCancel(ctx), ctd.WithProcessKill); delErr != nil && retErr == nil {
			retErr = fmt.Errorf("deleting buildkit task %s: %w", id, delErr)
		}
	}()

	if hook, ok := ns.(containerdexecutor.OnCreateRuntimer); ok {
		if err := hook.OnCreateRuntime(task.Pid()); err != nil {
			return err
		}
	}
	return runBuildkitProcess(ctx, task, process.Stdin != nil, process.Resize, process.Signal, process.Meta.ValidExitCodes, onStarted)
}

func (e *buildkitExecutor) Exec(ctx context.Context, id string, process executor.ProcessInfo) (retErr error) {
	ctx = namespaces.WithNamespace(ctx, e.namespace)
	e.mu.Lock()
	state, ok := e.running[id]
	e.mu.Unlock()
	if !ok {
		return fmt.Errorf("buildkit container %s not found", id)
	}

	container, task, err := e.waitForRunningTask(ctx, id, state)
	if err != nil {
		return err
	}
	spec, err := container.Spec(ctx)
	if err != nil {
		return err
	}
	proc := spec.Process
	if process.Meta.User != "" {
		u, err := e.resolveUser(state.rootLayers, process.Meta.User)
		if err != nil {
			return err
		}
		proc.User = u
	}
	proc.Terminal = process.Meta.Tty
	proc.Args = process.Meta.Args
	if process.Meta.Cwd != "" {
		proc.Cwd = process.Meta.Cwd
	}
	if len(process.Meta.Env) > 0 {
		proc.Env = process.Meta.Env
	}

	execProc, err := task.Exec(ctx, identity.NewID(), proc, e.buildkitIO(process))
	if err != nil {
		return err
	}
	defer func() {
		if _, delErr := execProc.Delete(context.WithoutCancel(ctx)); delErr != nil && retErr == nil {
			retErr = fmt.Errorf("deleting buildkit exec %s in %s: %w", execProc.ID(), id, delErr)
		}
	}()
	return runBuildkitProcess(ctx, execProc, process.Stdin != nil, process.Resize, process.Signal, process.Meta.ValidExitCodes, nil)
}

func (e *buildkitExecutor) waitForRunningTask(ctx context.Context, id string, state *buildkitContainer) (ctd.Container, ctd.Task, error) {
	select {
	case <-state.ready:
	case <-ctx.Done():
		return nil, nil, context.Cause(ctx)
	case err, ok := <-state.done:
		if !ok || err == nil {
			return nil, nil, fmt.Errorf("buildkit container %s has stopped", id)
		}
		return nil, nil, fmt.Errorf("buildkit container %s exited: %w", id, err)
	}
	container, err := e.client.LoadContainer(ctx, id)
	if err != nil {
		select {
		case runErr, ok := <-state.done:
			if !ok || runErr == nil {
				return nil, nil, fmt.Errorf("buildkit container %s has stopped", id)
			}
			return nil, nil, fmt.Errorf("buildkit container %s exited: %w", id, runErr)
		default:
			return nil, nil, fmt.Errorf("loading running buildkit container %s: %w", id, err)
		}
	}
	task, err := container.Task(ctx, nil)
	if err != nil {
		return nil, nil, fmt.Errorf("loading running buildkit task %s: %w", id, err)
	}
	status, err := task.Status(ctx)
	if err != nil {
		return nil, nil, fmt.Errorf("reading buildkit task %s status: %w", id, err)
	}
	if status.Status != ctd.Running {
		return nil, nil, fmt.Errorf("buildkit container %s is %s, not running", id, status.Status)
	}
	return container, task, nil
}

func (e *buildkitExecutor) buildkitIO(process executor.ProcessInfo) cio.Creator {
	stdout := process.Stdout
	if stdout == nil {
		stdout = &iohelper.NopWriteCloser{Writer: io.Discard}
	}
	stderr := process.Stderr
	if stderr == nil {
		stderr = &iohelper.NopWriteCloser{Writer: io.Discard}
	}
	opts := []cio.Opt{
		cio.WithFIFODir(filepath.Join(e.root, "fifo")),
		cio.WithStreams(process.Stdin, stdout, stderr),
	}
	if process.Meta.Tty {
		opts = append(opts, cio.WithTerminal)
	}
	return cio.NewCreator(opts...)
}

func runBuildkitProcess(
	ctx context.Context,
	p ctd.Process,
	hasStdin bool,
	resize <-chan executor.WinSize,
	sigCh <-chan syscall.Signal,
	validExitCodes []int,
	started func(),
) error {
	statusCh, err := p.Wait(context.Background())
	if err != nil {
		return err
	}
	ioSet := p.IO()
	if err := p.Start(ctx); err != nil {
		ioSet.Cancel()
		ioSet.Wait()
		_ = ioSet.Close()
		return err
	}
	defer func() {
		ioSet.Wait()
		_ = ioSet.Close()
	}()
	if started != nil {
		started()
	}
	if !hasStdin {
		_ = p.CloseIO(ctx, ctd.WithStdinCloser)
	}

	evCtx, evCancel := context.WithCancel(ctx)
	defer evCancel()
	forwardProcessEvents(evCtx, p, resize, sigCh)
	return waitBuildkitExit(ctx, p, ioSet, statusCh, validExitCodes)
}

func forwardProcessEvents(ctx context.Context, p ctd.Process, resize <-chan executor.WinSize, sigCh <-chan syscall.Signal) {
	if resize != nil {
		go func() {
			for {
				select {
				case <-ctx.Done():
					return
				case sz, ok := <-resize:
					if !ok {
						return
					}
					_ = p.Resize(ctx, sz.Cols, sz.Rows)
				}
			}
		}()
	}
	if sigCh != nil {
		go func() {
			for {
				select {
				case <-ctx.Done():
					return
				case sig, ok := <-sigCh:
					if !ok {
						return
					}
					_ = p.Kill(ctx, sig)
				}
			}
		}()
	}
}

func waitBuildkitExit(ctx context.Context, p ctd.Process, ioSet cio.IO, statusCh <-chan ctd.ExitStatus, validExitCodes []int) error {
	var killCancel context.CancelFunc
	var killDone <-chan struct{}
	ctxDone := ctx.Done()
	for {
		select {
		case <-ctxDone:
			ctxDone = nil
			var killCtx context.Context
			killCtx, killCancel = context.WithTimeout(context.Background(), 10*time.Second)
			killDone = killCtx.Done()
			_ = p.Kill(killCtx, syscall.SIGKILL)
			ioSet.Cancel()
		case status := <-statusCh:
			if killCancel != nil {
				killCancel()
			}
			return buildkitExitError(ctx, status, validExitCodes)
		case <-killDone:
			if killCancel != nil {
				killCancel()
			}
			ioSet.Cancel()
			return errors.New("failed to kill buildkit process on cancel")
		}
	}
}

func buildkitExitError(ctx context.Context, status ctd.ExitStatus, validExitCodes []int) error {
	code := status.ExitCode()
	if validExitCodes == nil {
		if code == 0 {
			return nil
		}
	} else if slices.Contains(validExitCodes, int(code)) {
		return nil
	}
	exitErr := &gatewayapi.ExitError{ExitCode: code, Err: status.Error()}
	if code == gatewayapi.UnknownExitStatus && status.Error() != nil {
		exitErr.Err = fmt.Errorf("waiting for buildkit process: %w", status.Error())
	}
	if ctx.Err() != nil {
		exitErr.Err = fmt.Errorf("%w: %w", context.Cause(ctx), exitErr.Err)
	}
	return exitErr
}
