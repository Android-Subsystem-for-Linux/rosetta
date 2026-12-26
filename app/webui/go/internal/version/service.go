package version

import (
	"runtime"
	"strings"
	"sync/atomic"
	"time"

	"context"

	kit "kit.getarcane.app"
	"kit.getarcane.app/docker/streams/agg"
	"kit.getarcane.app/semver"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	// VersionService reports local WebUI build metadata without contacting upstream release feeds.
	VersionService struct {
		version   string
		revision  string
		streamHub *agg.Hub[types.VersionStreamEvent]
	}

	VersionServiceParams struct {
		AppVersion string
		Revision   string
	}
)

func NewVersionService(p VersionServiceParams) *VersionService {
	return &VersionService{
		version:   p.AppVersion,
		revision:  p.Revision,
		streamHub: &agg.Hub[types.VersionStreamEvent]{},
	}
}

func (s *VersionService) GetLatestVersion(_ context.Context) (string, error) {
	return s.normalizeVersion(s.version), nil
}

func (s *VersionService) IsNewer(latest, current string) bool {
	return semver.Compare(s.normalizeVersion(latest), s.normalizeVersion(current)) > 0
}

func (s *VersionService) normalizeVersion(ver string) string {
	ver = strings.TrimSpace(ver)
	if ver == "" {
		return "v0.0.0"
	}
	trimmed := strings.TrimPrefix(ver, "v")
	if trimmed == "" || trimmed[0] < '0' || trimmed[0] > '9' {
		return ver
	}
	ver = kit.EnsurePrefix(ver, "v")
	if !semver.IsValid(ver) {
		if idx := strings.IndexAny(ver, "-+"); idx > 0 {
			ver = ver[:idx]
		}
		parts := strings.Split(strings.TrimPrefix(ver, "v"), ".")
		for len(parts) < 3 {
			parts = append(parts, "0")
		}
		ver = "v" + strings.Join(parts[:3], ".")
	}
	return ver
}

func (s *VersionService) ReleaseURL(_ string) string {
	return ""
}

func (s *VersionService) GetVersionInformation(_ context.Context, currentVersion string) (*types.VersionCheck, error) {
	cur := s.normalizeVersion(currentVersion)
	if strings.TrimSpace(currentVersion) == "" {
		cur = s.normalizeVersion(s.version)
	}
	return &types.VersionCheck{
		CurrentVersion:  cur,
		UpdateAvailable: false,
	}, nil
}

func (s *VersionService) GetAppVersionInfo(_ context.Context) *types.VersionInfo {
	isSemver := semver.IsValid(strings.TrimSpace(s.version))
	ver := s.normalizeVersion(s.version)
	displayVersion := strings.TrimPrefix(strings.TrimSpace(s.version), "v")
	return &types.VersionInfo{
		CurrentVersion:   ver,
		DisplayVersion:   kit.Ternary(isSemver, "v"+displayVersion, displayVersion),
		Revision:         s.revision,
		ShortRevision:    config.ShortRevision(),
		GoVersion:        runtime.Version(),
		NodeVersion:      config.NodeVersion,
		SvelteKitVersion: config.SvelteKitVersion,
		BuildTime:        config.BuildTime,
		IsSemverVersion:  isSemver,
		IsStableVersion:  semver.IsStable(strings.TrimSpace(s.version)),
		UpdateAvailable:  false,
	}
}

func (s *VersionService) RunStreamProducer(ctx context.Context, events chan<- types.VersionStreamEvent) {
	s.streamHub.Subscribe(ctx, "local",
		func(runCtx context.Context, publish func(types.VersionStreamEvent)) {
			var sent atomic.Bool
			if !sent.Swap(true) {
				publish(types.VersionStreamEvent{
					Type:      "snapshot",
					Info:      s.GetAppVersionInfo(runCtx),
					Timestamp: time.Now(),
				})
			}
			<-runCtx.Done()
		},
		func(event types.VersionStreamEvent) bool {
			return agg.Send(ctx, events, event)
		})
}
