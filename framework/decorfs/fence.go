//go:build linux || android

package decorfs

// memoryFenceReads ensures that all preceding memory loads complete before any
// following memory loads.
func memoryFenceReads()

// memoryFenceWrites ensures that all preceding memory stores are visible before
// any following memory stores.
func memoryFenceWrites()
