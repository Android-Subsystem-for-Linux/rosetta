//go:build (linux || android) && !arm64

package boot

import "github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/binfmt"

func installSystemFormats(*binfmt.Registry) {}
