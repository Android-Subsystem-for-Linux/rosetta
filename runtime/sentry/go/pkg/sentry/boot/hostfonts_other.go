//go:build (linux || android) && (!android || !cgo)

package boot

import "github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/fsimpl/hostfonts"

func discoverHostSystemFonts() []hostfonts.FontEntry {
	return nil
}
