package startup

import "io/fs"

// ResolveDockerHost returns the configured Docker host URI unchanged on Android hosts.
func ResolveDockerHost(host string, _ func(string) (fs.FileInfo, error)) string {
	return host
}
