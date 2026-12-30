package environment

import (
	"hash/maphash"
	"sync"
)

type (
	// environmentCacheKey scopes cached records to a generation so loads that
	// started before a write are never served after it.
	environmentCacheKey struct {
		id  string
		gen uint64
	}

	runtimeWatchers struct {
		chans map[int]chan struct{}
		seq   int
		mu    sync.Mutex
	}
)

const (
	environmentCacheStripes = 64
)

var environmentCacheSeed = maphash.MakeSeed()
