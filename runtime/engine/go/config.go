package engine

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"

	"github.com/moby/moby/v2/daemon/command"
	"github.com/moby/moby/v2/daemon/pkg/registry"
	"github.com/moby/sys/atomicwriter"
	"golang.org/x/sys/unix"
)

// SocketPath returns the host Unix domain socket path that dockerd serves.
func (d *Daemon) SocketPath() string {
	return d.socketPath
}

// ReadConfig returns the current daemon.json contents.
func (d *Daemon) ReadConfig(ctx context.Context) (string, error) {
	if err := ctx.Err(); err != nil {
		return "", err
	}
	raw, err := os.ReadFile(d.configFile)
	if err != nil {
		return "", fmt.Errorf("engine: reading %s: %w", d.configFile, err)
	}
	return string(raw), nil
}

// UpdateConfig validates raw against dockerd's real configuration model and
// startup flags, atomically replaces daemon.json, and sends SIGHUP to this
// process so dockerd live-reloads reloadable settings such as
// registry-mirrors and insecure-registries.
func (d *Daemon) UpdateConfig(ctx context.Context, raw string) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	d.configMu.Lock()
	defer d.configMu.Unlock()
	if err := ctx.Err(); err != nil {
		return err
	}
	select {
	case <-d.done:
		return errors.New("engine: dockerd has stopped")
	default:
	}
	if err := writeValidatedDaemonConfig(ctx, d.configFile, d.root, d.dataDir, d.socketPath, raw); err != nil {
		return err
	}
	if err := unix.Kill(os.Getpid(), unix.SIGHUP); err != nil {
		return fmt.Errorf("engine: signaling config reload: %w", err)
	}
	return nil
}

func writeValidatedDaemonConfig(ctx context.Context, configFile, root, dataDir, socketPath, raw string) error {
	formatted, err := formatDaemonConfig(raw)
	if err != nil {
		return err
	}
	if err := validateDaemonConfig(ctx, configFile, root, dataDir, socketPath, formatted); err != nil {
		return err
	}
	if err := atomicwriter.WriteFile(configFile, formatted, 0o600); err != nil {
		return fmt.Errorf("engine: replacing %s: %w", configFile, err)
	}
	return nil
}

func formatDaemonConfig(raw string) ([]byte, error) {
	var parsed map[string]any
	if err := json.Unmarshal([]byte(raw), &parsed); err != nil {
		return nil, fmt.Errorf("engine: invalid daemon.json: %w", err)
	}
	if parsed == nil {
		return nil, errors.New("engine: daemon.json must be a JSON object")
	}
	formatted, err := json.MarshalIndent(parsed, "", "  ")
	if err != nil {
		return nil, fmt.Errorf("engine: formatting daemon.json: %w", err)
	}
	return append(formatted, '\n'), nil
}

func validateDaemonConfig(ctx context.Context, configFile, root, dataDir, socketPath string, formatted []byte) error {
	candidate, err := os.CreateTemp(filepath.Dir(configFile), ".daemon.json.validate-*")
	if err != nil {
		return fmt.Errorf("engine: staging daemon.json for validation: %w", err)
	}
	candidatePath := candidate.Name()
	defer func() { _ = os.Remove(candidatePath) }()

	if _, err := candidate.Write(formatted); err != nil {
		_ = candidate.Close()
		return fmt.Errorf("engine: writing candidate daemon.json: %w", err)
	}
	if err := candidate.Close(); err != nil {
		return fmt.Errorf("engine: closing candidate daemon.json: %w", err)
	}

	runner, err := command.NewDaemonRunner(io.Discard, io.Discard)
	if err != nil {
		return fmt.Errorf("engine: creating daemon config validator: %w", err)
	}
	cmd, ok := runner.(interface {
		SetArgs([]string)
		ExecuteContext(context.Context) error
	})
	if !ok {
		return errors.New("engine: daemon runner does not expose validation command")
	}
	args := append(daemonArgs(candidatePath, root, dataDir, socketPath), "--validate")
	cmd.SetArgs(args)
	// Invoke cobra ExecuteContext directly instead of runner.Run to avoid
	// configureGRPCLog's non-thread-safe grpclog.SetLoggerV2 while gRPC is live.
	if err := cmd.ExecuteContext(ctx); err != nil {
		msg := strings.ReplaceAll(err.Error(), candidatePath, "daemon.json")
		return fmt.Errorf("engine: invalid daemon.json: %s", msg)
	}

	// dockerd --validate checks registry-mirrors via config.Validate but does
	// not build registry.Service, so invalid insecure-registries would still
	// fail SIGHUP reload and next startup unless validated here too.
	var regOpts registry.ServiceOptions
	if err := json.Unmarshal(formatted, &regOpts); err != nil {
		return fmt.Errorf("engine: invalid registry options in daemon.json: %w", err)
	}
	if _, err := registry.NewService(regOpts); err != nil {
		return fmt.Errorf("engine: invalid daemon.json: %w", err)
	}
	return nil
}
