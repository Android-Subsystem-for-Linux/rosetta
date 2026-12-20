package engine

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"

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

// UpdateConfig validates raw as a JSON object, atomically replaces
// daemon.json, and sends SIGHUP to this process so dockerd live-reloads
// reloadable settings such as registry-mirrors and insecure-registries.
func (d *Daemon) UpdateConfig(ctx context.Context, raw string) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	d.configMu.Lock()
	defer d.configMu.Unlock()
	if err := ctx.Err(); err != nil {
		return err
	}
	if err := writeDaemonConfigAtomically(d.configFile, raw); err != nil {
		return err
	}
	select {
	case <-d.done:
		return errors.New("engine: dockerd has stopped")
	default:
	}
	if err := unix.Kill(os.Getpid(), unix.SIGHUP); err != nil {
		return fmt.Errorf("engine: signaling config reload: %w", err)
	}
	return nil
}

func writeDaemonConfigAtomically(configFile, raw string) error {
	var parsed map[string]any
	if err := json.Unmarshal([]byte(raw), &parsed); err != nil {
		return fmt.Errorf("engine: invalid daemon.json: %w", err)
	}
	if parsed == nil {
		return errors.New("engine: daemon.json must be a JSON object")
	}
	formatted, err := json.MarshalIndent(parsed, "", "  ")
	if err != nil {
		return fmt.Errorf("engine: formatting daemon.json: %w", err)
	}
	formatted = append(formatted, '\n')

	if err := atomicwriter.WriteFile(configFile, formatted, 0o600); err != nil {
		return fmt.Errorf("engine: replacing %s: %w", configFile, err)
	}
	return nil
}
