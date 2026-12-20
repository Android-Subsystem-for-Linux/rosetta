// Package engine runs Docker Engine in the engine Employee process: moby's
// dockerd with containerd embedded in the same process. Each container runs
// in a Sentry Employee that the Kotlin EngineTrade creates as its child.
package engine

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/gobind/goasync"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/logcat"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/proctitle"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/engine/internal/network"
	"github.com/containerd/log"
	"github.com/containerd/platforms"
	"github.com/moby/buildkit/cache/contenthash"
	cacheutil "github.com/moby/buildkit/cache/util"
	bkfile "github.com/moby/buildkit/solver/llbsolver/file"
	"github.com/moby/buildkit/util/archutil"
	"github.com/moby/moby/v2/daemon"
	"github.com/moby/moby/v2/daemon/builder"
	"github.com/moby/moby/v2/daemon/command"
	"github.com/moby/moby/v2/daemon/libnetwork"
	"github.com/moby/moby/v2/daemon/libnetwork/osl"
	"github.com/moby/moby/v2/daemon/libnetwork/resolvconf"
	"github.com/moby/moby/v2/daemon/snapshotter"
	"github.com/moby/moby/v2/daemon/volume/local"
	ocispec "github.com/opencontainers/image-spec/specs-go/v1"
	"github.com/sirupsen/logrus"
)

// DaemonCompletion receives the started Daemon from StartAsync.
type DaemonCompletion interface {
	Resolve(value *Daemon)
	Reject(msg string, canceled bool)
}

// ExecSessionCompletion receives the started ExecSession from Host.ExecAsync.
type ExecSessionCompletion interface {
	Resolve(value ExecSession)
	Reject(msg string, canceled bool)
}

// Host runs the ASL containers that back containerd tasks. Container IDs
// are ASL container IDs. FDs passed to Host belong to the callee.
type Host interface {
	// CreateAsync creates a container from an OCI spec and an encoded hosted
	// Rootfs, and resolves with the Sentry PID. When sandboxID is non-empty, the
	// container joins that existing container's Sentry and shares its network
	// namespace; pidTargetID and ipcTargetID optionally name a container in
	// the same Sentry whose PID or IPC namespace to share.
	CreateAsync(containerID, sandboxID, pidTargetID, ipcTargetID, specJSON string, rootfs []byte, cb goasync.Int64Completion) goasync.CancelHandle
	// StartAsync starts the init process with the given stdio and resolves with
	// the Sentry PID.
	StartAsync(containerID string, stdin, stdout, stderr int64, cb goasync.Int64Completion) goasync.CancelHandle
	// Signal sends a signal to the init process, or to all processes.
	Signal(containerID string, signal int32, all bool) error
	// SignalForeground sends a signal to the foreground process group of the
	// container's controlling terminal.
	SignalForeground(containerID string, signal int32) error
	PauseAsync(containerID string, cb goasync.VoidCompletion) goasync.CancelHandle
	ResumeAsync(containerID string, cb goasync.VoidCompletion) goasync.CancelHandle
	// CheckpointAsync saves the running container kernel into imagePath.
	CheckpointAsync(containerID, imagePath string, leaveRunning bool, cb goasync.VoidCompletion) goasync.CancelHandle
	// RestoreAsync rebuilds the container kernel from imagePath with the given
	// stdio and resolves with the Sentry PID.
	RestoreAsync(containerID, imagePath string, stdin, stdout, stderr int64, cb goasync.Int64Completion) goasync.CancelHandle
	// WriteCgroupControlAsync writes a cgroup control file of the container.
	WriteCgroupControlAsync(containerID, controller, groupPath, name, value string, cb goasync.VoidCompletion) goasync.CancelHandle
	// DeleteAsync stops the container if needed and removes it.
	DeleteAsync(containerID string, cb goasync.VoidCompletion) goasync.CancelHandle
	// DestroyContainer notifies the host that a Docker container has been
	// permanently removed (docker rm, not docker stop) so container-scoped
	// persistent host state such as anonymous vTPM NVRAM and AndroidKeyStore
	// wrapping keys can be purged.
	DestroyContainer(containerID string)
	// AddNetworkInterfaceAsync adds an Ethernet interface backed by a sealed
	// netring memfd and bidirectional eventfds to the initial network namespace
	// of the container, see SentryControl. config is an encoded hosted NetworkInterface.
	AddNetworkInterfaceAsync(containerID string, ringMemFD, txEventFD, rxEventFD int64, config []byte, cb goasync.VoidCompletion) goasync.CancelHandle
	RemoveNetworkInterfaceAsync(containerID, name string, cb goasync.VoidCompletion) goasync.CancelHandle
	// AddRouteAsync and RemoveRouteAsync change a route of the initial network
	// namespace. route is an encoded hosted Route.
	AddRouteAsync(containerID string, route []byte, cb goasync.VoidCompletion) goasync.CancelHandle
	RemoveRouteAsync(containerID string, route []byte, cb goasync.VoidCompletion) goasync.CancelHandle
	// ConnectAsync connects to address from the initial network namespace over
	// network, tcp or udp, and resolves with a socket FD that the caller owns,
	// see ISentry.
	ConnectAsync(containerID, network, address string, cb goasync.Int64Completion) goasync.CancelHandle
	// RedirectAsync makes what the initial network namespace sends to
	// guestAddress over network reach hostAddress on Android.
	RedirectAsync(containerID, network, guestAddress, hostAddress string, cb goasync.VoidCompletion) goasync.CancelHandle
	// ExecAsync starts a process in a running container from an encoded hosted
	// ExecRequest with the given stdio. listener receives its exit code.
	ExecAsync(containerID string, request []byte, stdin, stdout, stderr int64, listener ExecSessionListener, cb ExecSessionCompletion) goasync.CancelHandle
	// ProcessesAsync resolves with an encoded hosted ProcessList of the container.
	ProcessesAsync(containerID string, cb goasync.BytesCompletion) goasync.CancelHandle
	// StatsAsync resolves with an encoded hosted ContainerStats of the container.
	StatsAsync(containerID string, cb goasync.BytesCompletion) goasync.CancelHandle
	// StatPathAsync resolves with an encoded hosted PathStat for path in a running container.
	StatPathAsync(containerID, path string, cb goasync.BytesCompletion) goasync.CancelHandle
	// ArchivePathAsync writes an uncompressed tar of path in a running container
	// to outputFD (owned by callee) and resolves with an encoded hosted FileOpResult.
	ArchivePathAsync(containerID, path string, outputFD int64, cb goasync.BytesCompletion) goasync.CancelHandle
	// ExtractToDirAsync unpacks an uncompressed tar from inputFD (owned by callee)
	// into path in a running container with encoded ExtractOptions, resolving with
	// an encoded hosted FileOpResult.
	ExtractToDirAsync(containerID, path string, options []byte, inputFD int64, cb goasync.BytesCompletion) goasync.CancelHandle
}

// ExecSession is a process that Host.Exec started.
type ExecSession interface {
	Signal(signal int32) error
	SignalForeground(signal int32) error
}

// ExecSessionListener receives the exit code of an exec process.
type ExecSessionListener interface {
	OnExit(code int32)
}

// Daemon is a running dockerd.
type Daemon struct {
	runtime     *taskRuntime
	files       *decorfs.Host
	network     *network.Host
	tunnel      *apiTunnel
	configFile  string
	socketPath  string
	cancel      context.CancelFunc
	done        chan struct{}
	watcherDone chan struct{}
	err         error

	configMu sync.Mutex
	stopOnce sync.Once
	stopErr  error
}

// started records that this process has run dockerd. dockerd and containerd
// register process-global state, such as metrics and plugins, so a process
// runs the daemon at most once.
var (
	started     atomic.Bool
	logHookOnce sync.Once
)

// StartAsync 在 engine Employee 进程启动 dockerd(Kotlin EngineTrade 调用)。
// host 把 containerd task 映射到子 Sentry 的 SentryControl;日志由 engine 直接写 logcat。
func StartAsync(
	root, dataDir, apiSocket, platformList string,
	host Host,
	cb DaemonCompletion,
) goasync.CancelHandle {
	return goasync.Run(cb.Resolve, cb.Reject, func(ctx context.Context) (*Daemon, error) {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		d, err := start(root, dataDir, apiSocket, platformList, host)
		if err != nil {
			return nil, err
		}
		if err := ctx.Err(); err != nil {
			_ = goasync.AwaitVoid(context.Background(), d.StopAsync)
			return nil, err
		}
		return d, nil
	})
}

// start runs dockerd until StopAsync. The engine keeps its state in root, where
// daemon.json holds the user's daemon configuration. dataDir is the app data
// directory whose decorfs state the image layers share with the Sentries.
// apiSocket names the abstract Unix socket where "adb forward" clients tunnel
// the Docker API, see apiTunnel. platformList is the comma-separated OCI
// platforms that host can run, such as "linux/arm64,linux/amd64". The daemon
// log goes to logcat under the dockerd tag.
func start(root, dataDir, apiSocket, platformList string, host Host) (*Daemon, error) {
	if err := proctitle.Set("dockerd"); err != nil {
		log.L.WithError(err).Warn("the engine keeps its component name")
	}
	var supported []ocispec.Platform
	for _, p := range strings.Split(platformList, ",") {
		platform, err := platforms.Parse(p)
		if err != nil {
			return nil, err
		}
		supported = append(supported, platform)
	}
	if !started.CompareAndSwap(false, true) {
		return nil, errors.New("engine: dockerd already ran in this process")
	}
	committed := false
	defer func() {
		if !committed {
			started.Store(false)
		}
	}()
	configFile, err := writeConfig(root)
	if err != nil {
		return nil, err
	}
	// dockerd resolves symlinks in its data-root only when the directory
	// already exists, but the local volume driver compares resolved volume
	// paths with it; the app's /data/user/0 is a symlink to /data/data.
	if root, err = filepath.EvalSymlinks(root); err != nil {
		return nil, err
	}
	files, err := decorfs.OpenHost(dataDir)
	if err != nil {
		return nil, fmt.Errorf("engine: opening decorfs state in %s: %w", dataDir, err)
	}
	// Run full Scrub before starting containers when recovering from an
	// interrupted writer or once every 24 hours to reclaim dead metadata slots.
	if files.NeedsScrub(24 * time.Hour) {
		if report, scrubErr := files.Scrub(dataDir); scrubErr != nil {
			daemonLog.Write(logcat.Warn, fmt.Sprintf("decorfs scrub: %v", scrubErr))
		} else if report.Repaired() {
			daemonLog.Write(logcat.Info, fmt.Sprintf("decorfs scrub repaired: %+v", report))
		}
	}
	runner, err := command.NewDaemonRunner(io.Discard, io.Discard)
	if err != nil {
		_ = files.Close()
		return nil, err
	}
	logHookOnce.Do(func() {
		log.L.Logger.AddHook(logHook{})
	})
	run := filepath.Join(root, "run")
	// containerd's tasks service stages checkpoints under XDG_RUNTIME_DIR and
	// moby creates temporary directories under TMPDIR; Android's default temp
	// directory is not writable by an app.
	tmpDir := filepath.Join(run, "tmp")
	if err := os.MkdirAll(tmpDir, 0o700); err != nil {
		_ = files.Close()
		return nil, fmt.Errorf("engine: creating %s: %w", tmpDir, err)
	}
	if err := os.Setenv("TMPDIR", tmpDir); err != nil {
		_ = files.Close()
		return nil, fmt.Errorf("engine: setting TMPDIR: %w", err)
	}
	if err := os.Setenv("XDG_RUNTIME_DIR", run); err != nil {
		_ = files.Close()
		return nil, fmt.Errorf("engine: setting XDG_RUNTIME_DIR: %w", err)
	}
	// The daemon's network resolves names through the DNS of its gateway:
	// Android has no /etc/resolv.conf, and RootlessKit likewise gives rootless
	// Docker the resolv.conf of its network namespace.
	resolvConf := filepath.Join(run, "resolv.conf")
	if err := writeResolvConf(resolvConf); err != nil {
		_ = files.Close()
		return nil, fmt.Errorf("engine: writing %s: %w", resolvConf, err)
	}
	resolvconf.SetPath(resolvConf)
	socketPath := filepath.Join(run, "docker.sock")
	tunnel, err := startAPITunnel(apiSocket, socketPath)
	if err != nil {
		_ = files.Close()
		return nil, fmt.Errorf("engine: listening on @%s: %w", apiSocket, err)
	}
	// The daemon command reads its arguments from os.Args unless they are set.
	runner.(interface{ SetArgs([]string) }).SetArgs([]string{
		"--config-file", configFile,
		"--data-root", filepath.Join(root, "docker"),
		"--exec-root", run,
		"--pidfile", filepath.Join(run, "docker.pid"),
		"--host", "unix://" + socketPath,
		// An app cannot run a separate containerd.
		"--feature", "embedded-containerd=true",
		// Enables the checkpoint API routes backed by Sentry checkpoint/restore.
		"--experimental",
		// There is no docker-proxy binary: the bridge driver publishes ports
		// itself.
		"--userland-proxy=false",
		// tini is packaged in the APK EROFS image under opt/init/tini and
		// bind-mounted read-only by Sentry from the mounted image when --init is used.
		"--init-path", filepath.Join(assets.SourcePath(dataDir), assets.InitResourcePath),
	})

	committed = true
	runtime := registerTaskRuntime(host, dataDir, supported)
	net, err := network.New(containerNetworks{host: host, runtime: runtime})
	if err != nil {
		_ = tunnel.close()
		_ = files.Close()
		return nil, err
	}
	daemon.SetAnnotationLabelFilter(func(key string) bool {
		return strings.HasPrefix(key, "dev.asl.")
	})
	libnetwork.SetDrivers(net.RegisterDrivers)
	osl.SetNetwork(net)
	local.SetRemoveAll(files.RemoveAll)
	snapshotter.SetContainerFS(&containerFS{host: files, runtime: runtime, sentry: host})
	archutil.SetSupportedPlatforms(supported)
	bkFS := &buildkitFS{host: files}
	bkfile.SetBackend(bkFS)
	contenthash.SetChecksummer(bkFS.Checksum)
	cacheutil.SetMountReader(bkFS)
	builder.SetBuildkitExecutorFactory(newBuildkitExecutor(files))
	registerSnapshotter(files)
	registerDiffer(files)
	ctx, cancel := context.WithCancel(context.Background())
	d := &Daemon{
		runtime:     runtime,
		files:       files,
		network:     net,
		tunnel:      tunnel,
		configFile:  configFile,
		socketPath:  socketPath,
		cancel:      cancel,
		done:        make(chan struct{}),
		watcherDone: make(chan struct{}),
	}
	go func() {
		defer close(d.watcherDone)
		watchContainerDestroys(ctx, socketPath, host.DestroyContainer)
	}()
	go func() {
		defer close(d.done)
		d.err = runner.Run(ctx)
		if d.err != nil {
			log.G(ctx).WithError(d.err).Error("dockerd exited")
		}
	}()
	return d, nil
}

// StopAsync stops dockerd and resolves once it exits. Containers keep running,
// but their bridge networks end with the engine's network.
func (d *Daemon) StopAsync(cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
		d.stopOnce.Do(func() {
			tunnelErr := d.tunnel.close()
			d.cancel()
			<-d.watcherDone
			<-d.done
			d.network.Close()
			d.stopErr = errors.Join(tunnelErr, d.err, d.files.Close())
		})
		return d.stopErr
	})
}

// containerdConfig selects the engine's plugins in the embedded containerd, in
// a drop-in that dockerd merges before the user's.
const containerdConfig = `version = 4
required_plugins = [
  "io.containerd.runtime.v2.task",
  "io.containerd.differ.v1.` + differID + `",
  "io.containerd.snapshotter.v1.overlayfs",
]

[plugins."io.containerd.service.v1.diff-service"]
  default = ["` + differID + `"]
`

func writeResolvConf(path string) error {
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return err
	}
	return os.WriteFile(path, gateway.ResolvConf(), 0o644)
}

// writeConfig creates an empty daemon.json in root unless one exists, and
// writes the containerd drop-in next to it, where dockerd reads drop-ins. It
// returns the path of daemon.json.
func writeConfig(root string) (string, error) {
	dropIns := filepath.Join(root, "containerd.d")
	if err := os.MkdirAll(dropIns, 0o700); err != nil {
		return "", err
	}
	if err := os.WriteFile(filepath.Join(dropIns, "00-asl.toml"), []byte(containerdConfig), 0o600); err != nil {
		return "", err
	}
	configFile := filepath.Join(root, "daemon.json")
	f, err := os.OpenFile(configFile, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if errors.Is(err, os.ErrExist) {
		return configFile, nil
	}
	if err != nil {
		return "", err
	}
	_, err = f.WriteString("{}\n")
	return configFile, errors.Join(err, f.Close())
}

// ContainerExited reports that the init process of a container exited.
func (d *Daemon) ContainerExited(containerID string, code int32) {
	d.runtime.exited(containerID, uint32(code))
}

// daemonLog carries dockerd's logrus entries to logcat.
var daemonLog = logcat.New("dockerd")

type logHook struct{}

func (logHook) Levels() []logrus.Level { return logrus.AllLevels }

func (logHook) Fire(entry *logrus.Entry) error {
	line, err := entry.String()
	if err != nil {
		return err
	}
	daemonLog.Write(androidPriority(entry.Level), strings.TrimSuffix(line, "\n"))
	return nil
}

// androidPriority maps a logrus level to an android.util.Log priority.
func androidPriority(level logrus.Level) int32 {
	switch level {
	case logrus.TraceLevel, logrus.DebugLevel:
		return logcat.Debug
	case logrus.InfoLevel:
		return logcat.Info
	case logrus.WarnLevel:
		return logcat.Warn
	case logrus.ErrorLevel:
		return logcat.Error
	default:
		return logcat.Fatal
	}
}
