//go:build android && arm64 && cgo

package role

import (
	"context"
	"github.com/LukeXeon/rosetta/core/pkg/workers/sentry"
)

func ServeSentry(ctx context.Context, dataDir, cacheRoot, workerID, containerID string) error {
	return sentry.Serve(ctx, dataDir, cacheRoot, workerID, containerID)
}
