// Package engine runs Docker Engine in the engine Employee process: moby's
// dockerd with containerd embedded in the same process. Each container runs
// in a Sentry Employee that the Kotlin EngineService creates as its child.
package engine

import (
	"context"
	"encoding/pem"
	"errors"
	"fmt"
	"io"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/foundation/go/logcat"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/foundation/go/proctitle"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/engine/go/internal/network"
	"github.com/containerd/log"
	"github.com/containerd/platforms"
	"github.com/moby/buildkit/cache/contenthash"
	cacheutil "github.com/moby/buildkit/cache/util"
	bkfile "github.com/moby/buildkit/solver/llbsolver/file"
	"github.com/moby/buildkit/solver/pb"
	"github.com/moby/buildkit/util/apicaps"
	"github.com/moby/buildkit/util/archutil"
	bksystem "github.com/moby/buildkit/util/system"
	"github.com/moby/moby/v2/daemon"
	"github.com/moby/moby/v2/daemon/builder"
	"github.com/moby/moby/v2/daemon/command"
	"github.com/moby/moby/v2/daemon/libnetwork"
	"github.com/moby/moby/v2/daemon/libnetwork/osl"
	"github.com/moby/moby/v2/daemon/libnetwork/resolvconf"
	"github.com/moby/moby/v2/daemon/snapshotter"
	"github.com/moby/moby/v2/daemon/volume/local"
	"github.com/moby/sys/atomicwriter"
	ocispec "github.com/opencontainers/image-spec/specs-go/v1"
	"github.com/sirupsen/logrus"
	"golang.org/x/sys/unix"
)

// Host runs the ASL containers that back containerd tasks. Container IDs
// are ASL container IDs. FDs passed to Host belong to the callee.
//
//gobind:export
type Host interface {
	// Create creates a container from an OCI spec and an encoded hosted
	// Rootfs, and returns the Sentry PID. When sandboxID is non-empty, the
	// container joins that existing container's Sentry and shares its network
	// namespace; pidTargetID and ipcTargetID optionally name a container in
	// the same Sentry whose PID or IPC namespace to share.
	Create(ctx context.Context, containerID, sandboxID, pidTargetID, ipcTargetID, specJSON string, rootfs []byte) (int64, error)
	// Start starts the init process with the given stdio and returns
	// the Sentry PID.
	Start(ctx context.Context, containerID string, stdin, stdout, stderr int64) (int64, error)
	// Signal sends a signal to the init process, or to all processes.
	Signal(containerID string, signal int32, all bool) error
	// SignalForeground sends a signal to the foreground process group of the
	// container's controlling terminal.
	SignalForeground(containerID string, signal int32) error
	Pause(ctx context.Context, containerID string) error
	Resume(ctx context.Context, containerID string) error
	// Checkpoint saves the running container kernel into imagePath.
	Checkpoint(ctx context.Context, containerID, imagePath string, leaveRunning bool) error
	// Restore rebuilds the container kernel from imagePath with the given
	// stdio and returns the Sentry PID.
	Restore(ctx context.Context, containerID, imagePath string, stdin, stdout, stderr int64) (int64, error)
	// WriteCgroupControl writes a cgroup control file of the container.
	WriteCgroupControl(ctx context.Context, containerID, controller, groupPath, name, value string) error
	// Delete stops the container if needed and removes it.
	Delete(ctx context.Context, containerID string) error
	// DestroyContainer notifies the host that a Docker container has been
	// permanently removed (docker rm, not docker stop) so container-scoped
	// persistent host state such as anonymous vTPM NVRAM and AndroidKeyStore
	// wrapping keys can be purged.
	DestroyContainer(containerID string)
	// AddNetworkInterface adds an Ethernet interface backed by a sealed
	// netring memfd and bidirectional eventfds to the initial network namespace
	// of the container, see SentryControl. config is an encoded hosted NetworkInterface.
	AddNetworkInterface(ctx context.Context, containerID string, ringMemFD, txEventFD, rxEventFD int64, config []byte) error
	RemoveNetworkInterface(ctx context.Context, containerID, name string) error
	// AddRoute and RemoveRoute change a route of the initial network
	// namespace. route is an encoded hosted Route.
	AddRoute(ctx context.Context, containerID string, route []byte) error
	RemoveRoute(ctx context.Context, containerID string, route []byte) error
	// Connect connects to address from the initial network namespace over
	// network, tcp or udp, and returns a socket FD that the caller owns,
	// see ISentry.
	Connect(ctx context.Context, containerID, network, address string) (int64, error)
	// Redirect makes what the initial network namespace sends to
	// guestAddress over network reach hostAddress on Android.
	Redirect(ctx context.Context, containerID, network, guestAddress, hostAddress string) error
	// Unredirect removes any redirect registered for guestAddress over network.
	Unredirect(ctx context.Context, containerID, network, guestAddress string) error
	// Exec starts a process in a running container from an encoded hosted
	// ExecRequest with the given stdio. listener receives its exit code.
	Exec(ctx context.Context, containerID string, request []byte, stdin, stdout, stderr int64, listener ExecSessionListener) (ExecSession, error)
	// Processes returns an encoded hosted ProcessList of the container.
	Processes(ctx context.Context, containerID string) ([]byte, error)
	// Stats returns an encoded hosted ContainerStats of the container.
	Stats(ctx context.Context, containerID string) ([]byte, error)
	// StatPath returns an encoded hosted PathStat for path in a running container.
	StatPath(ctx context.Context, containerID, path string) ([]byte, error)
	// ReadPath returns an encoded hosted FileContent for path in a running
	// container, bounded to maxBytes.
	ReadPath(ctx context.Context, containerID, path string, maxBytes int64) ([]byte, error)
	// ArchivePath writes an uncompressed tar of path in a running container
	// to outputFD (owned by callee) and returns an encoded hosted FileOpResult.
	ArchivePath(ctx context.Context, containerID, path string, outputFD int64) ([]byte, error)
	// ExtractToDir unpacks an uncompressed tar from inputFD (owned by callee)
	// into path in a running container with encoded ExtractOptions, returning
	// an encoded hosted FileOpResult.
	ExtractToDir(ctx context.Context, containerID, path string, options []byte, inputFD int64) ([]byte, error)
}

// ExecSession is a process that Host.Exec started.
//
//gobind:export
type ExecSession interface {
	Signal(signal int32) error
	SignalForeground(signal int32) error
}

// ExecSessionListener receives the exit code of an exec process.
//
//gobind:export
type ExecSessionListener interface {
	OnExit(code int32)
}

// Daemon is a running dockerd.
//
//gobind:object
type Daemon struct {
	runtime     *taskRuntime
	files       *decorfs.Host
	network     *network.Host
	tunnel      *apiTunnel
	root        string
	dataDir     string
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

// Start 在 engine Employee 进程启动 dockerd(Kotlin EngineService 调用)。
// host 把 containerd task 映射到子 Sentry 的 SentryControl;日志由 engine 直接写 logcat。
//
//gobind:export
func Start(
	ctx context.Context,
	root, dataDir, apiSocket, platformList string,
	caCertsPEM []byte,
	host Host,
) (*Daemon, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	d, err := start(root, dataDir, apiSocket, platformList, caCertsPEM, host)
	if err != nil {
		return nil, err
	}
	if err := ctx.Err(); err != nil {
		_ = d.Stop(context.Background())
		return nil, err
	}
	return d, nil
}

// start runs dockerd until Stop. The engine keeps its state in root, where
// daemon.json holds the user's daemon configuration. dataDir is the app data
// directory whose decorfs state the image layers share with the Sentries.
// apiSocket names the abstract Unix socket where "adb forward" clients tunnel
// the Docker API, see apiTunnel. platformList is the comma-separated OCI
// platforms that host can run, such as "linux/arm64,linux/amd64". caCertsPEM,
// when valid, configures the daemon process's crypto/x509 trust roots from
// AndroidCAStore. The daemon log goes to logcat under the dockerd tag.
func start(root, dataDir, apiSocket, platformList string, caCertsPEM []byte, host Host) (*Daemon, error) {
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
	if _, err := writeConfig(root); err != nil {
		return nil, err
	}
	// dockerd resolves symlinks in its data-root only when the directory
	// already exists, but the local volume driver compares resolved volume
	// paths with it; the app's /data/user/0 is a symlink to /data/data.
	resolvedRoot, err := filepath.EvalSymlinks(root)
	if err != nil {
		return nil, err
	}
	root = resolvedRoot
	configFile := filepath.Join(root, "daemon.json")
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
	// directory is not writable by an app. Clear stale temp files (such as
	// BuildKit secret/SSH mount dirs from a crashed engine) via decorfs so
	// virtual metadata slots are reclaimed before recreating TMPDIR.
	tmpDir := filepath.Join(run, "tmp")
	_ = files.RemoveAll(tmpDir)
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
	if err := configureEngineCACerts(run, caCertsPEM); err != nil {
		_ = files.Close()
		return nil, err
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
	runner.(interface{ SetArgs([]string) }).SetArgs(daemonArgs(configFile, root, dataDir, socketPath))

	runtime := newTaskRuntime(host, dataDir)
	net, err := network.New(containerNetworks{host: host, runtime: runtime})
	if err != nil {
		_ = tunnel.close()
		_ = files.Close()
		return nil, err
	}
	committed = true
	runtime.register(supported)
	daemon.SetAnnotationLabelFilter(func(key string) bool {
		return strings.HasPrefix(key, mountspec.AnnotationPrefix)
	})
	libnetwork.SetDrivers(net.RegisterDrivers)
	osl.SetNetwork(net)
	local.SetRemoveAll(files.RemoveAll)
	bksystem.SetChown(decorfsChown(files))
	bksystem.SetRemoveAll(files.RemoveAll)
	snapshotter.SetContainerFS(&containerFS{host: files, runtime: runtime, sentry: host})
	archutil.SetSupportedPlatforms(supported)
	bkFS := &buildkitFS{host: files}
	bkfile.SetBackend(bkFS)
	contenthash.SetMountOpener(bkFS.OpenSnapshotFS)
	cacheutil.SetMountReader(bkFS)
	builder.SetBuildkitExecutorFactory(newBuildkitExecutor(files))
	pb.Caps.Init(apicaps.Cap{
		ID:                pb.CapMergeOp,
		Enabled:           false,
		Status:            apicaps.CapStatusExperimental,
		DisabledReasonMsg: "merge op is not supported on android",
	})
	pb.Caps.Init(apicaps.Cap{
		ID:                pb.CapDiffOp,
		Enabled:           false,
		Status:            apicaps.CapStatusExperimental,
		DisabledReasonMsg: "diff op is not supported on android",
	})
	registerSnapshotter(files)
	registerDiffer(files)
	ctx, cancel := context.WithCancel(context.Background())
	d := &Daemon{
		runtime:     runtime,
		files:       files,
		network:     net,
		tunnel:      tunnel,
		root:        root,
		dataDir:     dataDir,
		configFile:  configFile,
		socketPath:  socketPath,
		cancel:      cancel,
		done:        make(chan struct{}),
		watcherDone: make(chan struct{}),
	}
	// Ignore SIGHUP until dockerd's setupConfigReloadTrap installs signal.Notify,
	// so an early UpdateConfig cannot terminate the engine process during boot.
	signal.Ignore(unix.SIGHUP)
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

// Stop stops dockerd and returns once it exits. Containers keep running,
// but their bridge networks end with the engine's network.
func (d *Daemon) Stop(_ context.Context) error {
	d.stopOnce.Do(func() {
		tunnelErr := d.tunnel.close()
		d.cancel()
		<-d.watcherDone
		<-d.done
		d.network.Close()
		d.stopErr = errors.Join(tunnelErr, d.err, d.files.Close())
	})
	return d.stopErr
}

// defaultDaemonConfig initializes a brand-new daemon.json so published ports
// default to loopback 127.0.0.1 instead of Moby's 0.0.0.0 before dockerd boots.
const defaultDaemonConfig = "{\n  \"ip\": \"127.0.0.1\"\n}\n"

func daemonArgs(configFile, root, dataDir, socketPath string) []string {
	run := filepath.Join(root, "run")
	return []string{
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
		"--init-path", filepath.Join(mountspec.SourcePath(dataDir), mountspec.InitResourcePath),
	}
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

func configureEngineCACerts(run string, caCertsPEM []byte) error {
	caCertsPath := filepath.Join(run, "ca-certificates.crt")
	if len(caCertsPEM) == 0 {
		_ = os.Remove(caCertsPath)
		return nil
	}
	if block, _ := pem.Decode(caCertsPEM); block == nil || block.Type != "CERTIFICATE" || len(block.Bytes) == 0 {
		_ = os.Remove(caCertsPath)
		daemonLog.Write(logcat.Warn, "ignoring invalid host CA PEM bundle for dockerd")
		return nil
	}
	if err := atomicwriter.WriteFile(caCertsPath, caCertsPEM, 0o600); err != nil {
		return fmt.Errorf("engine: replacing %s: %w", caCertsPath, err)
	}
	if err := os.Setenv("SSL_CERT_FILE", caCertsPath); err != nil {
		return fmt.Errorf("engine: setting SSL_CERT_FILE: %w", err)
	}
	// Point SSL_CERT_DIR at a nonexistent path so Go crypto/x509 skips default
	// /system/etc/security/cacerts scanning and respects disabled system CAs.
	if err := os.Setenv("SSL_CERT_DIR", filepath.Join(run, "no-ca-cert-dir")); err != nil {
		return fmt.Errorf("engine: setting SSL_CERT_DIR: %w", err)
	}
	return nil
}

// writeConfig creates a default loopback-bound daemon.json in root unless one
// exists, and writes the containerd drop-in next to it, where dockerd reads
// drop-ins. It returns the path of daemon.json.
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
	_, err = f.WriteString(defaultDaemonConfig)
	return configFile, errors.Join(err, f.Close())
}

// decorfsChown records virtual UID/GID ownership in decorfs for host-staged
// BuildKit files (secrets, SSH sockets, HTTP/blob sources) that an unprivileged
// Android app cannot chown(2) on the host filesystem.
func decorfsChown(files *decorfs.Host) func(path string, uid, gid int) error {
	return func(path string, uid, gid int) error {
		if uid < 0 && gid < 0 {
			return nil
		}
		abs, err := filepath.Abs(path)
		if err != nil {
			return err
		}
		f, err := files.Resolve(abs, false)
		if err != nil {
			return err
		}
		defer f.Close()
		var opts decorfs.SetStatOptions
		if uid >= 0 {
			opts.Mask |= decorfs.SetStatUID
			opts.UID = uint32(uid)
		}
		if gid >= 0 {
			opts.Mask |= decorfs.SetStatGID
			opts.GID = uint32(gid)
		}
		_, err = f.SetStat(&opts, false)
		return err
	}
}

// ContainerExited reports that the init process of a container exited.
func (d *Daemon) ContainerExited(containerID string, code int32) {
	d.runtime.exited(containerID, uint32(code))
}

// SetContainerNetworkBinding 更新 Docker 网桥容器的 Android 多网络绑定；
// pinned 为 false 时清除绑定记录。
func (d *Daemon) SetContainerNetworkBinding(containerID string, pinned bool, handle int64) {
	d.network.SetContainerNetworkBinding(containerID, gateway.NetworkBindingFromHandle(pinned, handle))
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
