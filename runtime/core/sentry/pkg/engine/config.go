package engine

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/goasync"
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

	dir := filepath.Dir(configFile)
	tmp, err := os.CreateTemp(dir, ".daemon.json.*")
	if err != nil {
		return fmt.Errorf("engine: creating temp config in %s: %w", dir, err)
	}
	tmpPath := tmp.Name()
	keep := false
	defer func() {
		if !keep {
			_ = os.Remove(tmpPath)
		}
	}()
	if err := tmp.Chmod(0o600); err != nil {
		_ = tmp.Close()
		return fmt.Errorf("engine: chmod temp config: %w", err)
	}
	if _, err := tmp.Write(formatted); err != nil {
		_ = tmp.Close()
		return fmt.Errorf("engine: writing temp config: %w", err)
	}
	if err := tmp.Sync(); err != nil {
		_ = tmp.Close()
		return fmt.Errorf("engine: syncing temp config: %w", err)
	}
	if err := tmp.Close(); err != nil {
		return fmt.Errorf("engine: closing temp config: %w", err)
	}
	if err := os.Rename(tmpPath, configFile); err != nil {
		return fmt.Errorf("engine: replacing %s: %w", configFile, err)
	}
	keep = true
	return nil
}
