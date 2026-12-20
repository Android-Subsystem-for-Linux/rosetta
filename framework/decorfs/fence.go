//go:build linux || android

package decorfs

// memoryFenceReads ensures that all preceding memory loads complete before any
// following memory loads.
func memoryFenceReads()
