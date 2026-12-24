//go:build (linux || android) && !arm64

package boot

import "github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/binfmt"

func installSystemFormats(*binfmt.Registry) {}
