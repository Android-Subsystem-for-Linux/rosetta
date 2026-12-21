package engine

import (
	"archive/tar"
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/engine/go/internal/layer"
	"github.com/containerd/containerd/v2/core/mount"
	cacheutil "github.com/moby/buildkit/cache/util"
)

func TestMountSessionReusesViewAndCallsReleaseOnClose(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	defer func() { _ = host.Close() }()

	mounts := makeLayeredTestMounts(t, host, dataDir)
	var mountCalls, releaseCalls atomic.Int32
	mountFn := func() ([]mount.Mount, func() error, error) {
		mountCalls.Add(1)
		return mounts, func() error {
			releaseCalls.Add(1)
			return nil
		}, nil
	}

	sess := newMountViewSession(host, defaultMaxCachedFDs, defaultMaxCachedViews)
	ctx := context.Background()

	if _, err := sess.StatFile(ctx, "ref-a", mountFn, "/app/a.txt"); err != nil {
		t.Fatalf("StatFile: %v", err)
	}
	if _, err := sess.ReadDir(ctx, "ref-a", mountFn, cacheutil.ReadDirRequest{Path: "/app"}); err != nil {
		t.Fatalf("ReadDir: %v", err)
	}
	if dt, err := sess.ReadFile(ctx, "ref-a", mountFn, cacheutil.ReadRequest{Filename: "/app/b.txt"}, 64); err != nil || string(dt) != "beta-data" {
		t.Fatalf("ReadFile = %q, err = %v", dt, err)
	}
	if mountCalls.Load() != 1 || releaseCalls.Load() != 0 {
		t.Fatalf("during session: mounts=%d releases=%d, want 1, 0", mountCalls.Load(), releaseCalls.Load())
	}

	if err := sess.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}
	if releaseCalls.Load() != 1 {
		t.Fatalf("after Close: releases=%d, want 1", releaseCalls.Load())
	}
	if _, err := sess.StatFile(ctx, "ref-a", mountFn, "/app/a.txt"); !errors.Is(err, errMountSessionClosed) {
		t.Fatalf("StatFile after Close = %v, want errMountSessionClosed", err)
	}
}

func TestMountSessionFDBudgetAndLRUEviction(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	defer func() { _ = host.Close() }()

	mounts := makeLayeredTestMounts(t, host, dataDir) // 2 layers = 2 FDs per view
	released := make(map[string]int)
	var mu sync.Mutex
	mkMountFn := func(id string) cacheutil.MountFunc {
		return func() ([]mount.Mount, func() error, error) {
			return mounts, func() error {
				mu.Lock()
				released[id]++
				mu.Unlock()
				return nil
			}, nil
		}
	}

	// Budget of 4 FDs holds at most 2 two-layer views.
	sess := newMountViewSession(host, 4, 16)
	ctx := context.Background()

	if _, err := sess.StatFile(ctx, "A", mkMountFn("A"), "/app/b.txt"); err != nil {
		t.Fatalf("StatFile A: %v", err)
	}
	if _, err := sess.StatFile(ctx, "B", mkMountFn("B"), "/app/b.txt"); err != nil {
		t.Fatalf("StatFile B: %v", err)
	}
	// Touch A so B becomes least recently used.
	if _, err := sess.StatFile(ctx, "A", mkMountFn("A"), "/app/b.txt"); err != nil {
		t.Fatalf("StatFile A hit: %v", err)
	}
	if _, err := sess.StatFile(ctx, "C", mkMountFn("C"), "/app/b.txt"); err != nil {
		t.Fatalf("StatFile C: %v", err)
	}

	mu.Lock()
	relA, relB, relC := released["A"], released["B"], released["C"]
	mu.Unlock()
	if relA != 0 || relB != 1 || relC != 0 {
		t.Fatalf("after C insert: released A=%d B=%d C=%d, want 0, 1, 0", relA, relB, relC)
	}
	if err := sess.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}

	// Oversized view (2 layers > maxFDs=1) must not be cached and releases immediately.
	tiny := newMountViewSession(host, 1, 16)
	defer func() { _ = tiny.Close() }()
	if _, err := tiny.StatFile(ctx, "big", mkMountFn("big"), "/app/b.txt"); err != nil {
		t.Fatalf("StatFile big: %v", err)
	}
	mu.Lock()
	relBig := released["big"]
	mu.Unlock()
	if relBig != 1 {
		t.Fatalf("oversized view released=%d, want immediate release 1", relBig)
	}
}

func TestMountSessionConcurrentReadsAndCloseRace(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	defer func() { _ = host.Close() }()

	mounts := makeLayeredTestMounts(t, host, dataDir)
	var opens, releases atomic.Int32
	mountFn := func() ([]mount.Mount, func() error, error) {
		opens.Add(1)
		return mounts, func() error {
			releases.Add(1)
			return nil
		}, nil
	}

	// Tight budget forces concurrent evictions alongside parallel reads and Close.
	sess := newMountViewSession(host, 4, 2)
	ctx := context.Background()

	var wg sync.WaitGroup
	for g := range 16 {
		wg.Add(1)
		go func(worker int) {
			defer wg.Done()
			for i := range 30 {
				id := fmt.Sprintf("ref-%d", (worker+i)%4)
				switch i % 3 {
				case 0:
					_, err := sess.StatFile(ctx, id, mountFn, "/app/b.txt")
					if err != nil && !errors.Is(err, errMountSessionClosed) {
						t.Errorf("StatFile(%s): %v", id, err)
					}
				case 1:
					_, err := sess.ReadDir(ctx, id, mountFn, cacheutil.ReadDirRequest{Path: "/app"})
					if err != nil && !errors.Is(err, errMountSessionClosed) {
						t.Errorf("ReadDir(%s): %v", id, err)
					}
				default:
					_, err := sess.ReadFile(ctx, id, mountFn, cacheutil.ReadRequest{Filename: "/app/b.txt"}, 64)
					if err != nil && !errors.Is(err, errMountSessionClosed) {
						t.Errorf("ReadFile(%s): %v", id, err)
					}
				}
			}
		}(g)
	}
	time.Sleep(2 * time.Millisecond)
	_ = sess.Close()
	wg.Wait()

	if opens.Load() != releases.Load() {
		t.Fatalf("FD/mount leak: opens=%d != releases=%d", opens.Load(), releases.Load())
	}
}

func BenchmarkMountSessionStatAndReadFile(b *testing.B) {
	dataDir := b.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		b.Fatalf("OpenHost: %v", err)
	}
	defer func() { _ = host.Close() }()

	var layers []string
	for i := range 16 {
		dir := filepath.Join(dataDir, fmt.Sprintf("l%02d", i))
		if err := os.MkdirAll(dir, 0o755); err != nil {
			b.Fatalf("MkdirAll: %v", err)
		}
		if err := layer.Apply(host, dir, bytes.NewReader(buildTestLayerTar(b, []struct {
			hdr  tar.Header
			body string
		}{
			{tar.Header{Name: fmt.Sprintf("f%02d.txt", i), Typeflag: tar.TypeReg, Mode: 0o644}, "hello-layer"},
		}))); err != nil {
			b.Fatalf("Apply: %v", err)
		}
		layers = append(layers, dir)
	}
	mounts := []mount.Mount{{
		Type:    "overlay",
		Source:  "overlay",
		Options: []string{"upperdir=" + layers[0], "lowerdir=" + strings.Join(layers[1:], ":")},
	}}
	mountFn := func() ([]mount.Mount, func() error, error) {
		return mounts, func() error { return nil }, nil
	}
	ctx := context.Background()

	b.Run("uncached_reopen", func(b *testing.B) {
		for b.Loop() {
			sess := newMountViewSession(host, 0, 0)
			if _, err := sess.StatFile(ctx, "ref", mountFn, "/f15.txt"); err != nil {
				b.Fatalf("StatFile: %v", err)
			}
			if _, err := sess.ReadFile(ctx, "ref", mountFn, cacheutil.ReadRequest{Filename: "/f15.txt"}, 64); err != nil {
				b.Fatalf("ReadFile: %v", err)
			}
			_ = sess.Close()
		}
	})

	b.Run("cached_session", func(b *testing.B) {
		sess := newMountViewSession(host, defaultMaxCachedFDs, defaultMaxCachedViews)
		defer func() { _ = sess.Close() }()
		for b.Loop() {
			if _, err := sess.StatFile(ctx, "ref", mountFn, "/f15.txt"); err != nil {
				b.Fatalf("StatFile: %v", err)
			}
			if _, err := sess.ReadFile(ctx, "ref", mountFn, cacheutil.ReadRequest{Filename: "/f15.txt"}, 64); err != nil {
				b.Fatalf("ReadFile: %v", err)
			}
		}
	})
}
