//go:build darwin

package cache

import "os"

// publishFile has the same atomic, no-replacement semantics for arm64 host tests.
func publishFile(source, destination string) error { return os.Link(source, destination) }
