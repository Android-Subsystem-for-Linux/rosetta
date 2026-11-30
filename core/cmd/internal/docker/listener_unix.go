//go:build !windows

package docker

import (
	"net"
	"os"
	"path/filepath"
)

// defaultAddress is the Unix socket inside the user's home directory.
func defaultAddress() (string, error) {
	home, err := os.UserHomeDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(home, ".rosetta", "docker.sock"), nil
}

// listenLocal listens on a Unix socket and returns the docker endpoint of it.
// A socket left by an earlier run would make the listen fail and is removed.
func listenLocal(address string) (net.Listener, string, error) {
	path, err := filepath.Abs(address)
	if err != nil {
		return nil, "", err
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return nil, "", err
	}
	if info, err := os.Lstat(path); err == nil && info.Mode()&os.ModeSocket != 0 {
		if err := os.Remove(path); err != nil {
			return nil, "", err
		}
	}
	listener, err := net.Listen("unix", path)
	if err != nil {
		return nil, "", err
	}
	return listener, "unix://" + path, nil
}
