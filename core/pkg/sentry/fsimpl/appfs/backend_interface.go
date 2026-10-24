//go:build linux || android

package appfs

import "gvisor.dev/gvisor/pkg/sentry/fsimpl/gofer"

// BackendFile is the existing directfs host file contract used during migration.
type BackendFile = gofer.BackendFile
