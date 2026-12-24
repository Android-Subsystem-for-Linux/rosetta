//go:build android && cgo

package boot

/*
#include <android/system_fonts.h>
*/
import "C"

import "github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/fsimpl/hostfonts"

// discoverHostSystemFonts enumerates readable Android system and Mainline
// updated font files via the NDK ASystemFontIterator API (API 29+).
func discoverHostSystemFonts() []hostfonts.FontEntry {
	iter := C.ASystemFontIterator_open()
	if iter == nil {
		return nil
	}
	defer C.ASystemFontIterator_close(iter)

	var paths []string
	for {
		font := C.ASystemFontIterator_next(iter)
		if font == nil {
			break
		}
		if rawPath := C.AFont_getFontFilePath(font); rawPath != nil {
			paths = append(paths, C.GoString(rawPath))
		}
		C.AFont_close(font)
	}
	return collectSystemFontEntries(paths)
}
