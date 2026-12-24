//go:build (linux || android) && (!android || !cgo)

package boot

import "github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/fsimpl/hostfonts"

func discoverHostSystemFonts() []hostfonts.FontEntry {
	return nil
}
