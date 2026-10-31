//go:build linux || android

package appfs

import (
	"path/filepath"
	"sync"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"
)

func TestOpenStoreConcurrentColdStart(t *testing.T) {
	const (
		rounds  = 25
		workers = 16
	)
	for round := range rounds {
		path := filepath.Join(t.TempDir(), "filesystem.db")
		start := make(chan struct{})
		errors := make(chan error, workers)
		var wait sync.WaitGroup
		for range workers {
			wait.Go(func() {
				<-start
				store, err := openStore(path, assets.New())
				if err == nil {
					err = store.close()
				}
				errors <- err
			})
		}
		close(start)
		wait.Wait()
		close(errors)
		for err := range errors {
			if err != nil {
				t.Errorf("round %d: %v", round, err)
			}
		}
	}
}
