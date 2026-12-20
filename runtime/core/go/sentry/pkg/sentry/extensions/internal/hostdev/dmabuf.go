//go:build linux || android

package hostdev

// ExternalDmaBuf is implemented by non-virtgpu dma-buf file descriptions
// (such as v4l2 hardware video decode outputs and camera capture slots) that
// can be imported into DRM via DRM_IOCTL_PRIME_FD_TO_HANDLE for zero-copy KMS
// overlay scanout or GLES compositing.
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

// AhbLease identifies one cross-process AHardwareBuffer slot leased from a
// producer Trade over an established AhbBroker channel.
type AhbLease struct {
	PeerChannelID uint64
	PoolID        uint64
	BufID         uint64
	Generation    uint64
	Width         uint32
	Height        uint32
	FourCC        uint32
}

// PooledExternalDmaBuf is implemented by cross-process dma-buf FDs backed by
// a host AHardwareBuffer pool (such as /dev/video32 decoded frames and
// /dev/video0..N HW zero-copy camera slots).
type PooledExternalDmaBuf interface {
	ExternalDmaBuf
	// ProducerKey uniquely identifies the producing Trade process (e.g.
	// "codec:<socketPath>" or "camera:<socketPath>").
	ProducerKey() string
	// SlotKey identifies the logical frame or buffer slot on the producer.
	SlotKey() uint64
	// EnsureLeasedToPeer establishes (or reuses) a persistent (ctrl, side)
	// AHB channel to consumerKey and leases the current buffer to that peer.
	EnsureLeasedToPeer(
		consumerKey string,
		attachConsumer func(ctrlFD, sideFD int) (uint64, error),
	) (AhbLease, error)
}

// LocalCodecFrameDmaBuf is implemented by dma-buf FDs backed by a frame
// already resident in CodecTrade's VideoFrameStore (/dev/video32 output),
// enabling 0-hop local-frame submission into /dev/video33.
type LocalCodecFrameDmaBuf interface {
	LocalCodecFrameHandle() (frameHandle uint32, ok bool)
}

// CPUBackingDmaBuf is implemented by dma-buf FDs backed by a host sealed
// memfd (such as camera CPU_MEMFD capture buffers or dumb KMS buffers).
// The returned memfd is borrowed and remains valid while the caller holds
// a reference to the underlying vfs.FileDescription.
type CPUBackingDmaBuf interface {
	CPUMemfdBacking() (memfd int, size uint64, ok bool)
}

// GpuExportableDmaBuf is implemented by virtgpu PRIME dma-buf FDs so
// cross-process consumers (such as /dev/video33) can export 3D ColorBuffers
// via AhbBroker or fall back to CPU memfd for dumb buffers.
type GpuExportableDmaBuf interface {
	CPUBackingDmaBuf
	// ProducerKey uniquely identifies the DisplayTrade producer instance.
	ProducerKey() string
	// SnapshotImplicitWriteFenceFD returns a newly owned host fence FD
	// representing pending GPU writes on this buffer, or (-1, nil) if already
	// signaled.
	SnapshotImplicitWriteFenceFD() (int, error)
	// ImportReadReleaseFenceFD attaches a consumer read-completion host
	// fence FD to the buffer, always consuming ownership of fd.
	ImportReadReleaseFenceFD(fd int) error
	// AttachAhbConsumer attaches the producer end of an AHB channel pair
	// to DisplayTrade and returns DisplayTrade's peer_id.
	AttachAhbConsumer(ctrlFD, sideFD int) (uint64, error)
	// ExportToAhbPeer exports this ColorBuffer to peerID over the attached
	// channel. acquireFenceFD is borrowed (>= 0 if present, -1 otherwise).
	ExportToAhbPeer(peerID uint64, acquireFenceFD int) (AhbLease, error)
}
