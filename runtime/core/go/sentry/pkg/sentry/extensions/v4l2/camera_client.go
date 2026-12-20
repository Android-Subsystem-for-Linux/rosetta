//go:build linux || android

package v4l2

import (
	stdcontext "context"
	"fmt"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"github.com/godbus/dbus/v5"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

const (
	cameraObjectPath = dbus.ObjectPath("/dev/asl/Camera")

	camFacingBack         uint32 = 0
	camFacingFront        uint32 = 1
	camFacingExternal     uint32 = 2
	camPixfmtNV12         uint32 = 1
	camPixfmtYU12         uint32 = 2
	camPixfmtYUYV         uint32 = 3
	camStreamModeCPUMemfd uint32 = 0
	camStreamModeHWAhb    uint32 = 1
	camCapFlagHWZeroCopy  uint32 = 1 << 0
)

// CameraSize describes one discrete camera capture resolution and its max FPS.
type CameraSize struct {
	Width  uint32
	Height uint32
	MaxFPS uint32
}

// CameraInfo caches static metadata returned by CameraTrade's ListCameras
// so open/QUERYCAP/ENUM_FMT/S_FMT require zero host camera open.
type CameraInfo struct {
	CameraIndex        uint32
	Facing             uint32
	SensorOrientation  uint32
	MaxWidth           uint32
	MaxHeight          uint32
	MinWidth           uint32
	MinHeight          uint32
	SupportsHWZeroCopy bool
	Name               string
	Sizes              []CameraSize
}

type camFrameReadyEvent struct {
	slotIndex   uint32
	bytesUsed   uint32
	width       uint32
	height      uint32
	strideY     uint32
	strideUV    uint32
	uvOffset    uint32
	sequence    uint32
	timestampNs int64
	poolID      uint64
	bufID       uint64
	generation  uint64
	fenceFD     int
}

type camLeaseResp struct {
	poolID     uint64
	bufID      uint64
	generation uint64
	width      uint32
	height     uint32
}

type cameraEventSink interface {
	onFrameReady(ev camFrameReadyEvent)
	onCameraError(err error)
}

type cameraClient struct {
	conn    *dbus.Conn
	proxy   *Camera1
	sink    cameraEventSink
	closing atomic.Bool
}

func dialCameraClient(
	ctx stdcontext.Context,
	socketPath string,
	ensureHost EnsureHostFunc,
	broker *hostdev.AhbBroker,
	sink cameraEventSink,
) (*cameraClient, error) {
	var heal hostdev.EnsureHostFunc
	if ensureHost != nil {
		heal = func(hctx stdcontext.Context) error {
			if err := ensureHost(hctx); err != nil {
				return err
			}
			if broker != nil {
				broker.InvalidateKey(cameraProducerKey(socketPath))
			}
			return nil
		}
	}
	conn, err := hostdev.DialP2pDbusWithConnCtx(ctx, stdcontext.Background(), socketPath, heal)
	if err != nil {
		return nil, hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	c := &cameraClient{
		conn:  conn,
		proxy: NewCamera1(conn.Object(InterfaceCamera1, cameraObjectPath)),
		sink:  sink,
	}
	if sink != nil {
		sigCh := make(chan *dbus.Signal, 32)
		conn.Signal(sigCh)
		go c.signalLoop(sigCh)
	}
	return c, nil
}

// ProbeCameras queries CameraTrade for all available Android cameras.
func ProbeCameras(ctx stdcontext.Context, socketPath string, ensureHost EnsureHostFunc) ([]CameraInfo, error) {
	client, err := dialCameraClient(ctx, socketPath, ensureHost, nil, nil)
	if err != nil {
		return nil, err
	}
	defer client.close()
	return client.listCameras(ctx)
}

func (c *cameraClient) close() {
	c.closing.Store(true)
	_ = c.conn.Close()
}

func (c *cameraClient) signalLoop(sigCh <-chan *dbus.Signal) {
	for sig := range sigCh {
		parsed, err := LookupSignal(sig)
		if err != nil {
			hostdev.CloseSignalFDs(sig)
			continue
		}
		switch ev := parsed.(type) {
		case *Camera1FrameReadySignal:
			fenceFD, ferr := hostdev.TakeOptUnixFD(ev.Body.Fence)
			if ferr != nil {
				continue
			}
			c.sink.onFrameReady(camFrameReadyEvent{
				slotIndex:   ev.Body.SlotIndex,
				bytesUsed:   ev.Body.BytesUsed,
				width:       ev.Body.Width,
				height:      ev.Body.Height,
				strideY:     ev.Body.StrideY,
				strideUV:    ev.Body.StrideUv,
				uvOffset:    ev.Body.UvOffset,
				sequence:    ev.Body.Sequence,
				timestampNs: ev.Body.TimestampNs,
				poolID:      ev.Body.PoolId,
				bufID:       ev.Body.BufId,
				generation:  ev.Body.Generation,
				fenceFD:     fenceFD,
			})
		case *Camera1StreamErrorSignal:
			err := hostdev.DbusErrToLinux(dbus.Error{Name: ev.Body.ErrorName}, linuxerr.EIO)
			c.sink.onCameraError(err)
		}
	}
	if !c.closing.Load() && c.sink != nil {
		c.sink.onCameraError(linuxerr.EPIPE)
	}
}

func (c *cameraClient) listCameras(ctx stdcontext.Context) ([]CameraInfo, error) {
	raw, err := c.proxy.ListCameras(ctx)
	if err != nil {
		return nil, hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	out := make([]CameraInfo, 0, len(raw))
	for _, dev := range raw {
		name := dev.V8
		if name == "" {
			name = fmt.Sprintf("ASL Camera %d", dev.V0)
		}
		sizes := make([]CameraSize, 0, len(dev.V9))
		for _, sz := range dev.V9 {
			if sz.V0 > 0 && sz.V1 > 0 {
				fps := sz.V2
				if fps == 0 {
					fps = 30
				}
				sizes = append(sizes, CameraSize{Width: sz.V0, Height: sz.V1, MaxFPS: fps})
			}
		}
		out = append(out, CameraInfo{
			CameraIndex:        dev.V0,
			Facing:             dev.V1,
			SensorOrientation:  dev.V2,
			MaxWidth:           dev.V3,
			MaxHeight:          dev.V4,
			MinWidth:           dev.V5,
			MinHeight:          dev.V6,
			SupportsHWZeroCopy: dev.V7&camCapFlagHWZeroCopy != 0,
			Name:               name,
			Sizes:              sizes,
		})
	}
	return out, nil
}

type camStartParams struct {
	cameraIndex uint32
	mode        uint32
	pixfmt      uint32
	width       uint32
	height      uint32
	fps         uint32
	numSlots    uint32
}

func (c *cameraClient) startStream(p camStartParams) error {
	err := c.proxy.StartStream(
		stdcontext.Background(),
		p.cameraIndex,
		p.mode,
		p.pixfmt,
		p.width,
		p.height,
		p.fps,
		p.numSlots,
	)
	if err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *cameraClient) registerSlot(slotIndex, size uint32, memfd int) error {
	err := c.proxy.RegisterSlot(stdcontext.Background(), slotIndex, size, dbus.UnixFD(memfd))
	if err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *cameraClient) queueSlot(slotIndex uint32) error {
	err := c.proxy.QueueSlot(stdcontext.Background(), slotIndex)
	if err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *cameraClient) attachAhbConsumer(ctrlFD, sideFD int) (uint64, error) {
	peerID, err := c.proxy.AttachAhbConsumer(
		stdcontext.Background(),
		dbus.UnixFD(ctrlFD),
		dbus.UnixFD(sideFD),
	)
	if err != nil {
		return 0, hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return peerID, nil
}

func (c *cameraClient) leaseSlot(slotIndex uint32, peerID uint64) (camLeaseResp, error) {
	poolID, bufID, generation, width, height, err := c.proxy.LeaseSlot(
		stdcontext.Background(),
		slotIndex,
		peerID,
	)
	if err != nil {
		return camLeaseResp{}, hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return camLeaseResp{
		poolID:     poolID,
		bufID:      bufID,
		generation: generation,
		width:      width,
		height:     height,
	}, nil
}

func (c *cameraClient) stopStream() error {
	err := c.proxy.StopStream(stdcontext.Background())
	if err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}
