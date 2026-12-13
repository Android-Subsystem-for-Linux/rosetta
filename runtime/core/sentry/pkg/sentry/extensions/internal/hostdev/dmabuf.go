//go:build linux || android

package hostdev

// ExternalDmaBuf is implemented by non-virtgpu dma-buf file descriptions
// (such as v4l2 hardware video decode outputs) that can be imported into DRM
// via DRM_IOCTL_PRIME_FD_TO_HANDLE for zero-copy KMS overlay scanout or GLES
// compositing.
type ExternalDmaBuf interface {
	// ExternalResHandle returns the shared host handle (e.g. VideoFrameStore ID).
	ExternalResHandle() uint32
	// ExternalSize returns the logical byte size of the dma-buf.
	ExternalSize() uint64
	// DupAcquireFenceFD returns a newly duplicated host acquire sync_file FD,
	// or (-1, nil) if the frame is already ready.
	DupAcquireFenceFD() (int, error)
	// RetainBacking increments ownership of the external frame backing and
	// returns a release function invoked when the importing GEM object drops.
	RetainBacking() func()
}
