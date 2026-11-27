//go:build (linux || android) && !arm64

package boot

import "github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/binfmt"

func installSystemFormats(*binfmt.Registry) error { return nil }
