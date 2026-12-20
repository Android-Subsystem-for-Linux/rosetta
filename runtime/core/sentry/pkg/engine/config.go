package engine

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"
	"github.com/moby/sys/atomicwriter"
	"golang.org/x/sys/unix"
)

// SocketPath returns the host Unix domain socket path that dockerd serves.
func (d *Daemon) SocketPath() string {
	return d.socketPath
}

// ReadConfigAsync resolves with the current daemon.json contents.
func (d *Daemon) ReadConfigAsync(cb goasync.StringCompletion) goasync.CancelHandle {
	return goasync.RunString(cb, func(context.Context) (string, error) {
		raw, err := os.ReadFile(d.configFile)
		if err != nil {
			return "", fmt.Errorf("engine: reading %s: %w", d.configFile, err)
		}
		return string(raw), nil
	})
}

// UpdateConfigAsync validates raw as a JSON object, atomically replaces
// daemon.json, and sends SIGHUP to this process so dockerd live-reloads
// reloadable settings such as registry-mirrors and insecure-registries.
func (d *Daemon) UpdateConfigAsync(raw string, cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
		d.configMu.Lock()
		defer d.configMu.Unlock()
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
	})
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
