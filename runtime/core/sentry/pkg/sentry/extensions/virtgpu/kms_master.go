//go:build linux || android

package virtgpu

import (
	"bytes"
	"fmt"

	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/waiter"
)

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
