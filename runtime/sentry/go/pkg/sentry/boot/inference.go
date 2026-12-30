//go:build linux || android

package boot

import (
	stdctx "context"
	"errors"
	"sync"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"github.com/godbus/dbus/v5"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

const (
	inferenceObjectPath   dbus.ObjectPath = "/dev/asl/Inference"
	inferenceMinBackoff                   = 100 * time.Millisecond
	inferenceMaxBackoff                   = 2 * time.Second
	inferenceAttachBudget                 = 5 * time.Second
)

// inferenceSession maintains the host-only P2P D-Bus link (`<hex16>/dbus.sock`)
// between Sentry and host `InferenceService`, exporting `dev.asl.Shm1` on each
// connection and reconnecting automatically if `InferenceService` restarts.
type inferenceSession struct {
	socketPath string
	ensureHost hostdev.EnsureHostFunc
	exporter   *hostdev.ShmExporter
	mns        *vfs.MountNamespace

	ctx    stdctx.Context
	cancel stdctx.CancelFunc
	wg     sync.WaitGroup

	mu   sync.Mutex
	conn *dbus.Conn
}

func startInferenceSession(
	socketPath string,
	k *kernel.Kernel,
	creds *auth.Credentials,
	mns *vfs.MountNamespace,
	ensureHost hostdev.EnsureHostFunc,
) *inferenceSession {
	mns.IncRef()
	ctx, cancel := stdctx.WithCancel(stdctx.Background())
	s := &inferenceSession{
		socketPath: socketPath,
		ensureHost: ensureHost,
		exporter:   hostdev.NewShmExporter(k, creds, mns),
		mns:        mns,
		ctx:        ctx,
		cancel:     cancel,
	}
	s.wg.Add(1)
	go s.runLoop()
	return s
}

func (s *inferenceSession) runLoop() {
	defer s.wg.Done()
	backoff := inferenceMinBackoff
	for {
		if s.ctx.Err() != nil {
			return
		}
		healthy, err := s.runSingleSession()
		if s.ctx.Err() != nil {
			return
		}
		if healthy {
			backoff = inferenceMinBackoff
		}
		log.Debugf("boot: inference P2P D-Bus session ended (%v); retrying in %v", err, backoff)
		select {
		case <-s.ctx.Done():
			return
		case <-time.After(backoff):
		}
		if backoff < inferenceMaxBackoff {
			backoff = min(backoff*2, inferenceMaxBackoff)
		}
	}
}

func (s *inferenceSession) runSingleSession() (bool, error) {
	conn, err := hostdev.DialP2pDbus(s.ctx, s.socketPath, s.ensureHost)
	if err != nil {
		return false, err
	}
	s.setConn(conn)
	defer func() {
		s.clearConn(conn)
		_ = conn.Close()
	}()

	if err := s.exporter.ExportOn(conn); err != nil {
		return false, err
	}
	attachCtx, cancel := stdctx.WithTimeout(s.ctx, inferenceAttachBudget)
	err = NewInference1(conn.Object(InterfaceInference1, inferenceObjectPath)).Attach(attachCtx)
	cancel()
	if err != nil {
		return false, err
	}

	select {
	case <-s.ctx.Done():
		return true, s.ctx.Err()
	case <-conn.Context().Done():
		return true, errors.New("p2p dbus connection closed")
	}
}

func (s *inferenceSession) setConn(conn *dbus.Conn) {
	s.mu.Lock()
	s.conn = conn
	s.mu.Unlock()
}

func (s *inferenceSession) clearConn(conn *dbus.Conn) {
	s.mu.Lock()
	if s.conn == conn {
		s.conn = nil
	}
	s.mu.Unlock()
}

func (s *inferenceSession) close(k *kernel.Kernel) {
	s.cancel()
	s.mu.Lock()
	conn := s.conn
	s.conn = nil
	s.mu.Unlock()
	if conn != nil {
		_ = conn.Close()
	}
	s.wg.Wait()
	if s.exporter != nil {
		s.exporter.Close()
	}
	if s.mns != nil {
		s.mns.DecRef(k.SupervisorContext())
		s.mns = nil
	}
}
