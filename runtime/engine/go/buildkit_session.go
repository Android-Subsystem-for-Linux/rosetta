package engine

import (
	"container/list"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"strings"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/engine/go/internal/layer"
	cacheutil "github.com/moby/buildkit/cache/util"
	"github.com/moby/patternmatcher"
	fstypes "github.com/tonistiigi/fsutil/types"
)

const (
	defaultMaxCachedFDs   = 128
	defaultMaxCachedViews = 16
)

var errMountSessionClosed = errors.New("gateway mount session is closed")

// NewSession implements cacheutil.MountReader.
func (b *buildkitFS) NewSession() cacheutil.MountSession {
	return newMountViewSession(b.host, defaultMaxCachedFDs, defaultMaxCachedViews)
}

type cachedMountView struct {
	id      string
	view    *layer.View
	release func() error
	fds     int
	elem    *list.Element
	refs    int // guarded by mountViewSession.mu
}

func (e *cachedMountView) close() error {
	e.view.Close()
	if e.release != nil {
		return e.release()
	}
	return nil
}

// mountViewSession caches read-only layer.Views across gateway ReadFile,
// ReadDir, and StatFile calls within one session under a strict FD budget.
// Refcounting prevents Close or LRU eviction from closing FDs while an
// in-flight RPC is reading from the view.
type mountViewSession struct {
	host     *decorfs.Host
	maxFDs   int
	maxViews int

	mu       sync.Mutex
	closed   bool
	totalFDs int
	entries  map[string]*cachedMountView
	lru      *list.List
}

func newMountViewSession(host *decorfs.Host, maxFDs, maxViews int) *mountViewSession {
	return &mountViewSession{
		host:     host,
		maxFDs:   maxFDs,
		maxViews: maxViews,
		entries:  make(map[string]*cachedMountView),
		lru:      list.New(),
	}
}

func (s *mountViewSession) acquire(id string, mountFn cacheutil.MountFunc) (*cachedMountView, error) {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return nil, errMountSessionClosed
	}
	if id != "" {
		if e, ok := s.entries[id]; ok {
			s.lru.MoveToFront(e.elem)
			e.refs++
			s.mu.Unlock()
			return e, nil
		}
	}
	s.mu.Unlock()

	mounts, release, err := mountFn()
	if err != nil {
		return nil, err
	}
	layers, err := mountLayers(mounts)
	if err != nil {
		if release != nil {
			_ = release()
		}
		return nil, err
	}
	v, err := layer.OpenView(s.host, layers, false, nil)
	if err != nil {
		if release != nil {
			_ = release()
		}
		return nil, err
	}
	return s.insertOrReuse(id, v, release, len(layers))
}

func (s *mountViewSession) insertOrReuse(id string, v *layer.View, release func() error, fds int) (*cachedMountView, error) {
	entry := &cachedMountView{id: id, view: v, release: release, fds: fds, refs: 1}
	var toClose []*cachedMountView

	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		_ = entry.close()
		return nil, errMountSessionClosed
	}
	if id != "" {
		if existing, ok := s.entries[id]; ok {
			s.lru.MoveToFront(existing.elem)
			existing.refs++
			s.mu.Unlock()
			_ = entry.close()
			return existing, nil
		}
		if fds <= s.maxFDs && s.maxViews > 0 {
			entry.refs = 2 // 1 cache ownership + 1 active caller
			entry.elem = s.lru.PushFront(entry)
			s.entries[id] = entry
			s.totalFDs += fds
			toClose = s.evictLocked(entry)
		}
	}
	s.mu.Unlock()

	for _, e := range toClose {
		_ = e.close()
	}
	return entry, nil
}

func (s *mountViewSession) evictLocked(keep *cachedMountView) []*cachedMountView {
	var toClose []*cachedMountView
	for s.totalFDs > s.maxFDs || len(s.entries) > s.maxViews {
		back := s.lru.Back()
		if back == nil {
			break
		}
		e := back.Value.(*cachedMountView)
		if e == keep {
			break
		}
		s.lru.Remove(back)
		delete(s.entries, e.id)
		e.elem = nil
		s.totalFDs -= e.fds
		e.refs--
		if e.refs == 0 {
			toClose = append(toClose, e)
		}
	}
	return toClose
}

func (s *mountViewSession) releaseEntry(e *cachedMountView) {
	s.mu.Lock()
	e.refs--
	shouldClose := e.refs == 0
	s.mu.Unlock()
	if shouldClose {
		_ = e.close()
	}
}

func (s *mountViewSession) Close() error {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return nil
	}
	s.closed = true
	toClose := make([]*cachedMountView, 0, len(s.entries))
	for id, e := range s.entries {
		delete(s.entries, id)
		e.elem = nil
		e.refs--
		if e.refs == 0 {
			toClose = append(toClose, e)
		}
	}
	s.lru.Init()
	s.totalFDs = 0
	s.mu.Unlock()

	var closeErr error
	for _, e := range toClose {
		closeErr = errors.Join(closeErr, e.close())
	}
	return closeErr
}

func (s *mountViewSession) ReadFile(_ context.Context, id string, mountFn cacheutil.MountFunc, req cacheutil.ReadRequest, maxSize int) ([]byte, error) {
	entry, err := s.acquire(id, mountFn)
	if err != nil {
		return nil, err
	}
	defer s.releaseEntry(entry)
	return readFileFromView(entry.view, req, maxSize)
}

func (s *mountViewSession) ReadDir(_ context.Context, id string, mountFn cacheutil.MountFunc, req cacheutil.ReadDirRequest) ([]*fstypes.Stat, error) {
	entry, err := s.acquire(id, mountFn)
	if err != nil {
		return nil, err
	}
	defer s.releaseEntry(entry)
	return readDirFromView(entry.view, req)
}

func (s *mountViewSession) StatFile(_ context.Context, id string, mountFn cacheutil.MountFunc, p string) (*fstypes.Stat, error) {
	entry, err := s.acquire(id, mountFn)
	if err != nil {
		return nil, err
	}
	defer s.releaseEntry(entry)
	return statFileFromView(entry.view, p)
}

func readFileFromView(v *layer.View, req cacheutil.ReadRequest, maxSize int) ([]byte, error) {
	f, err := v.OpenFile(req.Filename)
	if err != nil {
		return nil, &os.PathError{Op: "open", Path: req.Filename, Err: err}
	}
	defer func() { _ = f.Close() }()

	var rdr io.Reader
	var rangeLimited bool
	if req.Range != nil {
		if req.Range.Offset < 0 || req.Range.Length < 0 {
			return nil, fmt.Errorf("invalid range for %s", req.Filename)
		}
		length := req.Range.Length
		if length > maxSize+1 {
			length = maxSize + 1
			rangeLimited = true
		}
		rdr = io.NewSectionReader(f, int64(req.Range.Offset), int64(length))
	} else {
		rdr = io.LimitReader(f, int64(maxSize)+1)
	}
	dt, err := io.ReadAll(rdr)
	if err != nil {
		return nil, err
	}
	if (req.Range == nil || rangeLimited) && len(dt) > maxSize {
		return nil, fmt.Errorf("%s exceeds maximum allowed size of %d bytes", req.Filename, maxSize)
	}
	return dt, nil
}

func readDirFromView(v *layer.View, req cacheutil.ReadDirRequest) ([]*fstypes.Stat, error) {
	entries, err := v.ReadDirEntries(req.Path)
	if err != nil {
		return nil, err
	}
	var matcher *patternmatcher.PatternMatcher
	if req.IncludePattern != "" {
		matcher, err = patternmatcher.New([]string{req.IncludePattern})
		if err != nil {
			return nil, err
		}
	}
	out := make([]*fstypes.Stat, 0, len(entries))
	for _, e := range entries {
		if matcher != nil {
			if m, err := matcher.MatchesOrParentMatches(e.Name); err != nil || !m {
				continue
			}
		}
		out = append(out, entryToFSStat(e, e.Name))
	}
	return out, nil
}

func statFileFromView(v *layer.View, p string) (*fstypes.Stat, error) {
	info, err := v.StatRaw(p, false)
	if err != nil {
		return nil, &os.PathError{Op: "stat", Path: p, Err: err}
	}
	return entryToFSStat(info, strings.TrimPrefix(path.Clean("/"+p), "/")), nil
}
