//go:build linux || android

package virtgpu

import (
	"bytes"
	"fmt"
	"slices"
	"sync"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/inet"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/waiter"
)

type kmsBlob struct {
	id        uint32
	data      []byte
	immutable bool
	owner     *drmFD
}

type kmsFB struct {
	id        uint32
	owner     *drmFD
	obj       *gemObject
	width     uint32
	height    uint32
	fourcc    uint32
	flags     uint32
	pitches   [4]uint32
	offsets   [4]uint32
	modifier  uint64
	numPlanes int
	closed    bool
}

type kmsPlaneState struct {
	index           uint32
	id              uint32
	planeType       uint32
	zposPropID      uint32
	formats         []uint32
	inFormatsBlobID uint32

	fbID         uint32
	crtcID       uint32
	srcX         uint32
	srcY         uint32
	srcW         uint32
	srcH         uint32
	crtcX        int32
	crtcY        int32
	crtcW        uint32
	crtcH        uint32
	hotspotX     int32
	hotspotY     int32
	alpha        uint32
	blendMode    uint32
	damageBlobID uint32
}

type kmsPendingFlip struct {
	commitID  uint64
	client    *drmFD
	userData  uint64
	wantEvent bool
	outFence  *hostdev.HostFence
	done      chan struct{}
}

type vblankResult struct {
	seq  uint64
	tsNs int64
}

type kmsVBlankWaiter struct {
	targetSeq uint64
	client    *drmFD
	userData  uint64
	eventType uint32
	done      chan struct{}
	res       vblankResult
}

// kmsState holds the shared DRM/KMS mode-setting state for one virtual display
// device (/dev/dri/card0 + /dev/dri/renderD128).
type kmsState struct {
	mu sync.Mutex

	client    *kmsClient
	ctx       context.Context
	netns     *inet.Namespace
	monoClock ktime.Clock
	seqNum    atomic.Uint64

	// Display geometry & EDID.
	display    kmsDisplayInfo
	edid       []byte
	edidBlobID uint32
	modes      [][sizeDrmModeInfo]byte

	// Connector / CRTC / Plane state.
	connCrtcID  uint32
	dpms        uint64
	linkStatus  uint64
	crtcActive  bool
	crtcModeID  uint32
	crtcMode    [sizeDrmModeInfo]byte
	crtcHasMode bool
	planes      [kmsNumPlanes]kmsPlaneState

	// Object registries.
	nextObjID uint32
	blobs     map[uint32]*kmsBlob
	fbs       map[uint32]*kmsFB

	// Master & auth magic.
	master    *drmFD
	nextMagic uint32
	magics    map[uint32]*drmFD

	// Flip & VBlank tracking.
	nextCommitID  uint64
	pendingFlip   *kmsPendingFlip
	flipDoneCond  chan struct{} // closed and replaced whenever pendingFlip becomes nil
	vblankSeq     uint64
	vblankNs      int64
	vblankWaiters []*kmsVBlankWaiter
}

func hostMonotonicNow() int64 {
	var ts unix.Timespec
	_ = unix.ClockGettime(unix.CLOCK_MONOTONIC, &ts)
	return ts.Nano()
}

func (s *kmsState) guestMonotonicNow() int64 {
	if s.monoClock != nil {
		return max(int64(0), s.monoClock.Now().Nanoseconds())
	}
	return hostMonotonicNow()
}

// hostToGuestMonotonic translates a host CLOCK_MONOTONIC timestamp (such as
// SurfaceFlinger latch time) into the guest kernel's CLOCK_MONOTONIC domain
// while preserving sub-millisecond hardware VSYNC timing.
func (s *kmsState) hostToGuestMonotonic(hostTSNs int64) int64 {
	guestNow := s.guestMonotonicNow()
	if hostTSNs <= 0 {
		return guestNow
	}
	delta := hostTSNs - hostMonotonicNow()
	if delta < -int64(time.Second) || delta > int64(time.Second) {
		return guestNow
	}
	return max(int64(0), guestNow+delta)
}

func newKmsState(ctx context.Context, netns *inet.Namespace, monoClock ktime.Clock) *kmsState {
	s := &kmsState{
		ctx:       ctx,
		netns:     netns,
		monoClock: monoClock,
		nextObjID: 100,
		blobs:     make(map[uint32]*kmsBlob),
		fbs:       make(map[uint32]*kmsFB),
		magics:    make(map[uint32]*drmFD),
		vblankSeq: 1,
	}
	s.vblankNs = s.guestMonotonicNow()
	s.initPlanesLocked()
	s.applyDisplayLocked(kmsDisplayInfo{
		width:      1080,
		height:     1920,
		refreshMHz: 60000,
		mmWidth:    68,
		mmHeight:   150,
		generation: 1,
		attached:   true,
		formats:    defaultPrimaryFormats(),
	})
	return s
}

func (s *kmsState) initPlanesLocked() {
	types := [kmsNumPlanes]uint32{
		drmPlaneTypePrimary,
		drmPlaneTypeOverlay,
		drmPlaneTypeOverlay,
		drmPlaneTypeCursor,
	}
	zprops := [kmsNumPlanes]uint32{
		propPlaneZpos0,
		propPlaneZpos1,
		propPlaneZpos2,
		propPlaneZpos3,
	}
	for i := range kmsNumPlanes {
		s.planes[i] = kmsPlaneState{
			index:      uint32(i),
			id:         kmsPlaneBaseID + uint32(i),
			planeType:  types[i],
			zposPropID: zprops[i],
			alpha:      0xffff,
			blendMode:  1, // Pre-multiplied
		}
	}
}

func (s *kmsState) allocObjIDLocked() uint32 {
	id := s.nextObjID
	s.nextObjID++
	if s.nextObjID < 100 {
		s.nextObjID = 100
	}
	return id
}

func (s *kmsState) createImmutableBlobLocked(data []byte) uint32 {
	id := s.allocObjIDLocked()
	cp := append([]byte(nil), data...)
	s.blobs[id] = &kmsBlob{id: id, data: cp, immutable: true}
	return id
}

func (s *kmsState) applyDisplayLocked(info kmsDisplayInfo) {
	if info.width == 0 {
		info.width = 1080
	}
	if info.height == 0 {
		info.height = 1920
	}
	if info.refreshMHz == 0 {
		info.refreshMHz = 60000
	}
	if info.mmWidth == 0 {
		info.mmWidth = 68
	}
	if info.mmHeight == 0 {
		info.mmHeight = 150
	}
	if len(info.formats) == 0 {
		info.formats = defaultPrimaryFormats()
	}

	s.display = info
	var primaryMode [sizeDrmModeInfo]byte
	encodeModeInfo(primaryMode[:], info.width, info.height, info.refreshMHz, true)
	modes := [][sizeDrmModeInfo]byte{primaryMode}
	if info.width != info.height {
		var rotatedMode [sizeDrmModeInfo]byte
		encodeModeInfo(rotatedMode[:], info.height, info.width, info.refreshMHz, false)
		modes = append(modes, rotatedMode)
	}
	s.modes = modes

	// Refresh EDID immutable blob (replacing old blob ID so compositors detect changes).
	edid := buildEDID14(info.width, info.height, info.refreshMHz, info.mmWidth, info.mmHeight)
	s.edid = edid
	if s.edidBlobID != 0 {
		delete(s.blobs, s.edidBlobID)
	}
	s.edidBlobID = s.createImmutableBlobLocked(edid)

	// Refresh per-plane formats and IN_FORMATS blobs.
	primaryFmts := append([]uint32(nil), info.formats...)
	overlayFmts := defaultOverlayFormats(primaryFmts)
	cursorFmts := defaultCursorFormats()
	for i := range kmsNumPlanes {
		var fmts []uint32
		switch s.planes[i].planeType {
		case drmPlaneTypePrimary:
			fmts = primaryFmts
		case drmPlaneTypeOverlay:
			fmts = overlayFmts
		case drmPlaneTypeCursor:
			fmts = cursorFmts
		}
		if !slices.Equal(s.planes[i].formats, fmts) || s.planes[i].inFormatsBlobID == 0 {
			s.planes[i].formats = fmts
			if s.planes[i].inFormatsBlobID != 0 {
				delete(s.blobs, s.planes[i].inFormatsBlobID)
			}
			s.planes[i].inFormatsBlobID = s.createImmutableBlobLocked(buildInFormatsBlob(fmts))
		}
	}
}

func (s *kmsState) connectHost(kmsSocket string) {
	if kmsSocket == "" {
		return
	}
	client, err := dialKmsClient(kmsSocket, s)
	if err != nil {
		return
	}
	info, err := client.getDisplayInfo()
	s.mu.Lock()
	s.client = client
	if err == nil {
		s.applyDisplayLocked(info)
	}
	s.mu.Unlock()
}

func (s *kmsState) closeHost() {
	s.mu.Lock()
	client := s.client
	s.client = nil
	s.mu.Unlock()
	if client != nil {
		client.close()
	}
}

func (s *kmsState) hostClient() *kmsClient {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.client
}

// kmsEventHandler callbacks (invoked on kmsClient reader goroutine).
func (s *kmsState) onDisplayChanged(info kmsDisplayInfo) {
	s.mu.Lock()
	geomChanged := s.display.width != info.width ||
		s.display.height != info.height ||
		s.display.refreshMHz != info.refreshMHz ||
		s.display.mmWidth != info.mmWidth ||
		s.display.mmHeight != info.mmHeight
	s.applyDisplayLocked(info)
	if geomChanged && s.crtcActive && !info.outputManagerActive {
		// Compositors without zwlr_output_manager_v1 (KWin, Mutter) rely on DRM
		// link-status=Bad (1) + HOTPLUG=1 to reload modes/EDID and modeset.
		// When asl-guest-agent owns zwlr_output_manager_v1 (wlroots/phoc), keep
		// link-status=Good so wlroots updates the output in-place without
		// disconnecting the built-in connector.
		s.linkStatus = 1
	}
	ctx := s.ctx
	netns := s.netns
	s.mu.Unlock()

	if ctx != nil && netns != nil {
		seq := s.seqNum.Add(1)
		broadcastHotplugUevent(ctx, netns, seq)
	}
}

func (s *kmsState) onFlipComplete(commitID, seq uint64, tsNs int64, presentFenceFD int) {
	s.mu.Lock()
	if seq > s.vblankSeq {
		s.vblankSeq = seq
	} else {
		s.vblankSeq++
		seq = s.vblankSeq
	}
	tsNs = max(s.vblankNs, s.hostToGuestMonotonic(tsNs))
	s.vblankNs = tsNs
	pf := s.pendingFlip
	if pf != nil && (commitID == 0 || pf.commitID == commitID) {
		s.pendingFlip = nil
		if s.flipDoneCond != nil {
			close(s.flipDoneCond)
			s.flipDoneCond = nil
		}
	} else {
		pf = nil
	}
	readyWaiters := s.popReadyVBlankWaitersLocked(seq)
	s.mu.Unlock()

	if pf != nil {
		if pf.outFence != nil {
			pf.outFence.Complete(presentFenceFD)
			pf.outFence.DecRef()
			presentFenceFD = -1
		}
		if pf.wantEvent && pf.client != nil {
			pf.client.enqueueEvent(encodeEventVBlank(drmEventFlipComplete, pf.userData, seq, tsNs))
		}
		if pf.done != nil {
			close(pf.done)
		}
	}
	if presentFenceFD >= 0 {
		_ = unixClose(presentFenceFD)
	}
	deliverVBlankWaiters(readyWaiters, seq, tsNs)
}

func (s *kmsState) onVBlank(seq uint64, tsNs int64) {
	s.mu.Lock()
	if seq > s.vblankSeq {
		s.vblankSeq = seq
	} else {
		s.vblankSeq++
		seq = s.vblankSeq
	}
	tsNs = max(s.vblankNs, s.hostToGuestMonotonic(tsNs))
	s.vblankNs = tsNs
	readyWaiters := s.popReadyVBlankWaitersLocked(seq)
	s.mu.Unlock()
	deliverVBlankWaiters(readyWaiters, seq, tsNs)
}

func (s *kmsState) onHostDisconnected() {
	s.mu.Lock()
	pf := s.pendingFlip
	s.pendingFlip = nil
	if s.flipDoneCond != nil {
		close(s.flipDoneCond)
		s.flipDoneCond = nil
	}
	waiters := s.vblankWaiters
	s.vblankWaiters = nil
	seq := s.vblankSeq + 1
	s.vblankSeq = seq
	tsNs := max(s.vblankNs, s.guestMonotonicNow())
	s.vblankNs = tsNs
	s.mu.Unlock()

	if pf != nil {
		if pf.outFence != nil {
			pf.outFence.Complete(-1)
			pf.outFence.DecRef()
		}
		if pf.wantEvent && pf.client != nil {
			pf.client.enqueueEvent(encodeEventVBlank(drmEventFlipComplete, pf.userData, seq, tsNs))
		}
		if pf.done != nil {
			close(pf.done)
		}
	}
	deliverVBlankWaiters(waiters, seq, tsNs)
}

func (s *kmsState) popReadyVBlankWaitersLocked(seq uint64) []*kmsVBlankWaiter {
	var ready []*kmsVBlankWaiter
	kept := s.vblankWaiters[:0]
	for _, w := range s.vblankWaiters {
		if w.targetSeq <= seq {
			ready = append(ready, w)
		} else {
			kept = append(kept, w)
		}
	}
	s.vblankWaiters = kept
	return ready
}

func deliverVBlankWaiters(waiters []*kmsVBlankWaiter, seq uint64, tsNs int64) {
	for _, w := range waiters {
		if w.done != nil {
			w.res = vblankResult{seq: seq, tsNs: tsNs}
			close(w.done)
			continue
		}
		if w.client != nil {
			if w.eventType == drmEventCrtcSequence {
				w.client.enqueueEvent(encodeEventCrtcSequence(w.userData, seq, tsNs))
			} else {
				w.client.enqueueEvent(encodeEventVBlank(drmEventVBlank, w.userData, seq, tsNs))
			}
		}
	}
}

func encodeEventVBlank(evType uint32, userData, seq uint64, tsNs int64) []byte {
	var buf [sizeDrmEventVBlank]byte
	put32(buf[:], 0, evType)
	put32(buf[:], 4, sizeDrmEventVBlank)
	put64(buf[:], 8, userData)
	if tsNs < 0 {
		tsNs = 0
	}
	put32(buf[:], 16, uint32(tsNs/1_000_000_000))
	put32(buf[:], 20, uint32((tsNs%1_000_000_000)/1_000))
	put32(buf[:], 24, uint32(seq))
	put32(buf[:], 28, kmsCrtcID)
	return buf[:]
}

func encodeEventCrtcSequence(userData, seq uint64, tsNs int64) []byte {
	var buf [sizeDrmEventCrtcSeq]byte
	put32(buf[:], 0, drmEventCrtcSequence)
	put32(buf[:], 4, sizeDrmEventCrtcSeq)
	put64(buf[:], 8, userData)
	put64(buf[:], 16, uint64(tsNs))
	put64(buf[:], 24, seq)
	return buf[:]
}

// Master & client lifecycle.
func (s *kmsState) acquireMasterOnOpen(c *drmFD) {
	s.mu.Lock()
	if s.master == nil {
		s.master = c
	}
	s.mu.Unlock()
}

func (s *kmsState) setMaster(c *drmFD) error {
	if !c.isPrimary {
		return linuxerr.EINVAL
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.master != nil && s.master != c {
		return linuxerr.EBUSY
	}
	s.master = c
	return nil
}

func (s *kmsState) dropMaster(c *drmFD) error {
	if !c.isPrimary {
		return linuxerr.EINVAL
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.master != c {
		return linuxerr.EINVAL
	}
	s.master = nil
	return nil
}

func (s *kmsState) isMaster(c *drmFD) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.master == c
}

func (s *kmsState) requireMaster(c *drmFD) error {
	if !c.isPrimary || !s.isMaster(c) {
		return linuxerr.EACCES
	}
	return nil
}

func (s *kmsState) getMagic(c *drmFD) uint32 {
	s.mu.Lock()
	defer s.mu.Unlock()
	if c.magic == 0 {
		s.nextMagic++
		if s.nextMagic == 0 {
			s.nextMagic = 1
		}
		c.magic = s.nextMagic
		s.magics[c.magic] = c
	}
	return c.magic
}

func (s *kmsState) authMagic(c *drmFD, magic uint32) error {
	if err := s.requireMaster(c); err != nil {
		return err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if _, ok := s.magics[magic]; !ok {
		return linuxerr.EINVAL
	}
	delete(s.magics, magic)
	return nil
}

func (s *kmsState) releaseClient(c *drmFD) {
	var rmFBs []*kmsFB
	s.mu.Lock()
	if s.master == c {
		s.master = nil
	}
	if c.magic != 0 {
		delete(s.magics, c.magic)
	}
	// Cancel any pending vblank waiters targeting this FD.
	kept := s.vblankWaiters[:0]
	for _, w := range s.vblankWaiters {
		if w.client != c {
			kept = append(kept, w)
		}
	}
	s.vblankWaiters = kept
	// Detach pendingFlip event target if this FD is closing.
	if s.pendingFlip != nil && s.pendingFlip.client == c {
		s.pendingFlip.client = nil
		s.pendingFlip.wantEvent = false
	}
	// Release user blobs owned by c (except active crtcModeID, which becomes unowned).
	for id, blob := range s.blobs {
		if blob.owner == c {
			if id == s.crtcModeID {
				blob.owner = nil
			} else {
				delete(s.blobs, id)
			}
		}
	}
	// Release FBs owned by c and clear planes referencing them.
	for id, fb := range s.fbs {
		if fb.owner == c {
			delete(s.fbs, id)
			for i := range kmsNumPlanes {
				if s.planes[i].fbID == id {
					s.planes[i].fbID = 0
					s.planes[i].crtcID = 0
				}
			}
			rmFBs = append(rmFBs, fb)
		}
	}
	host := s.client
	s.mu.Unlock()

	for _, fb := range rmFBs {
		if host != nil {
			_ = host.rmFB(fb.id)
		}
		if fb.obj != nil {
			fb.obj.decRef()
		}
	}
}

func (s *kmsState) fbInUseLocked(fbID uint32) bool {
	for i := range kmsNumPlanes {
		if s.planes[i].fbID == fbID {
			return true
		}
	}
	return false
}

func (s *kmsState) pruneClosedFBsLocked() []*kmsFB {
	var retired []*kmsFB
	for id, fb := range s.fbs {
		if fb.closed && !s.fbInUseLocked(id) {
			delete(s.fbs, id)
			retired = append(retired, fb)
		}
	}
	return retired
}

// Dynamic sysfs readers for /sys/devices/platform/virtio_gpu/drm/card0/card0-DSI-1/*.
func (s *kmsState) sysfsModes(_ context.Context, buf *bytes.Buffer) error {
	s.mu.Lock()
	w, h := s.display.width, s.display.height
	s.mu.Unlock()
	fmt.Fprintf(buf, "%dx%d\n", w, h)
	if w != h {
		fmt.Fprintf(buf, "%dx%d\n", h, w)
	}
	return nil
}

func (s *kmsState) sysfsEDID(_ context.Context, buf *bytes.Buffer) error {
	s.mu.Lock()
	edid := append([]byte(nil), s.edid...)
	s.mu.Unlock()
	_, _ = buf.Write(edid)
	return nil
}

func (s *kmsState) sysfsEnabled(_ context.Context, buf *bytes.Buffer) error {
	s.mu.Lock()
	active := s.crtcActive
	s.mu.Unlock()
	if active {
		buf.WriteString("enabled\n")
	} else {
		buf.WriteString("disabled\n")
	}
	return nil
}

// Event queue helpers on drmFD.
func (c *drmFD) enqueueEvent(pkt []byte) {
	c.eventMu.Lock()
	if len(c.events) < 256 {
		cp := append([]byte(nil), pkt...)
		c.events = append(c.events, cp)
	}
	c.eventMu.Unlock()
	c.eventWQ.Notify(waiter.ReadableEvents)
}

func (c *drmFD) hasEvents() bool {
	c.eventMu.Lock()
	has := len(c.events) > 0
	c.eventMu.Unlock()
	return has
}
