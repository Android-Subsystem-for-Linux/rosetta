//go:build !android

package androidapi

func StatxAllowed() bool      { return true }
func MembarrierAllowed() bool { return true }
