//go:build !linux

package host

func readBootTimeNanos() (int64, bool) {
	return 0, false
}
