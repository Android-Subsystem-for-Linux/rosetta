//go:build (linux || android) && (!android || !cgo)

package gateway

func setSockNetwork(_ uint64, _ int) error {
	return nil
}
