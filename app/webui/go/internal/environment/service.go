package environment

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"hash/maphash"
	"log/slog"
	"os"
	"strings"
	"sync/atomic"
	"time"

	"go.uber.org/fx"
	"gorm.io/gorm"

	mobyClient "github.com/moby/moby/client"

	kit "kit.getarcane.app"
	"kit.getarcane.app/cache"
	"kit.getarcane.app/mapping"
	"kit.getarcane.app/normalization"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	dockerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/docker"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	EnvironmentService struct {
		*Lister

		db               *database.DB
		dockerService    *dockerInternal.DockerClientService
		environmentCache *cache.Cache[environmentCacheKey, Environment]
		config           *config.Config
		runtimeWatchers  runtimeWatchers
		environmentGens  [environmentCacheStripes]atomic.Uint64
	}

	EnvironmentServiceParams struct {
		fx.In

		DB            *database.DB
		DockerService *dockerInternal.DockerClientService
		Lister        *Lister
		Config        *config.Config
	}
)

const (
	LocalEnvironmentID           = "0"
	localEnvironmentFallbackName = "Local"
	legacyLocalEnvironmentName   = "Local Docker"

	environmentCacheTTL    = 30 * time.Second
	environmentLoadTimeout = 10 * time.Second
	localPingTimeout       = 5 * time.Second
)

var ErrEnvironmentNotFound = common.Classify(common.ErrNotFound, errors.New("environment not found"))

func NewEnvironmentService(p EnvironmentServiceParams) *EnvironmentService {
	lister := p.Lister
	if lister == nil {
		lister = NewLister(ListerParams{DB: p.DB, Config: p.Config})
	}
	return &EnvironmentService{
		Lister:        lister,
		db:            p.DB,
		dockerService: p.DockerService,
		// Caches records by ID, including misses, for hot paths that read only CRUD-managed fields.
		environmentCache: &cache.Cache[environmentCacheKey, Environment]{
			Capacity:        64,
			TTL:             environmentCacheTTL,
			JanitorInterval: environmentCacheTTL,
			CacheMisses:     true,
		},
		config:          p.Config,
		runtimeWatchers: runtimeWatchers{chans: make(map[int]chan struct{})},
	}
}

func (s *EnvironmentService) ResolveEnvironmentName(ctx context.Context, environmentID string) string {
	environmentID = cmp.Or(strings.TrimSpace(environmentID), LocalEnvironmentID)
	env, err := s.GetEnvironmentByIDCached(ctx, environmentID)
	if err != nil {
		if !errors.Is(err, context.Canceled) {
			slog.WarnContext(ctx, "failed to resolve environment name", "environmentId", environmentID, "error", err)
		}
		return DisplayName(environmentID, "")
	}
	return DisplayName(env.ID, env.Name)
}

func (s *EnvironmentService) EnsureLocalEnvironment(ctx context.Context, appUrl string) error {
	hostName := func() string {
		var dockerName string
		if s.dockerService != nil {
			info, _ := s.dockerService.Call(ctx, dockerInternal.TimeoutDockerAPI, func(ctx context.Context, dockerClient *mobyClient.Client) (mobyClient.SystemInfoResult, error) {
				return dockerClient.Info(ctx, mobyClient.InfoOptions{})
			})
			dockerName = strings.TrimSpace(info.Info.Name)
		}
		osHostName, _ := os.Hostname()
		return cmp.Or(dockerName, strings.TrimSpace(osHostName), localEnvironmentFallbackName)
	}

	var existingEnv Environment
	err := s.db.WithContext(ctx).Where("id = ?", LocalEnvironmentID).First(&existingEnv).Error

	if err == nil {
		updates := map[string]any{}
		if existingEnv.ApiUrl != appUrl {
			updates["api_url"] = appUrl
		}
		if existingEnv.Name == legacyLocalEnvironmentName {
			updates["name"] = hostName()
		}
		if len(updates) == 0 {
			return nil
		}
		if updateLocalErr := s.db.WithContext(ctx).Model(&existingEnv).Updates(updates).Error; updateLocalErr != nil {
			return fmt.Errorf("failed to update local environment: %w", updateLocalErr)
		}
		s.invalidateEnvironmentCache(LocalEnvironmentID)
		slog.InfoContext(ctx, "updated local environment", "id", LocalEnvironmentID, "updates", updates)
		return nil
	}

	if !errors.Is(err, gorm.ErrRecordNotFound) {
		return fmt.Errorf("failed to check for local environment: %w", err)
	}

	now := time.Now()
	if createLocalEnvironmentErr := s.db.WithContext(ctx).Create(&Environment{
		BaseModel: database.BaseModel{
			ID:        LocalEnvironmentID,
			CreatedAt: now,
			UpdatedAt: new(now),
		},
		Name:    hostName(),
		ApiUrl:  appUrl,
		Status:  string(EnvironmentStatusOnline),
		Enabled: true,
	}).Error; createLocalEnvironmentErr != nil {
		return fmt.Errorf("failed to create local environment: %w", createLocalEnvironmentErr)
	}
	s.invalidateEnvironmentCache(LocalEnvironmentID)

	slog.InfoContext(ctx, "created local environment record", "id", LocalEnvironmentID)
	return nil
}

func (s *EnvironmentService) GetEnvironmentByID(ctx context.Context, id string) (*Environment, error) {
	var envRecord Environment
	if err := s.db.WithContext(ctx).Where("id = ?", id).First(&envRecord).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return nil, ErrEnvironmentNotFound
		}
		return nil, fmt.Errorf("failed to get environment: %w", err)
	}
	return &envRecord, nil
}

func (s *EnvironmentService) UpdateEnvironment(ctx context.Context, id string, updates map[string]any) (*Environment, error) {
	if name, ok := updates["name"].(string); ok {
		updates["name"] = normalization.Text(name, normalization.TextOptions{Trim: true, NFC: true})
	}
	if _, err := s.GetEnvironmentByID(ctx, id); err != nil {
		return nil, err
	}

	updates["updated_at"] = new(time.Now())

	if updateEnvironmentErr := s.db.WithContext(ctx).Model(&Environment{}).Where("id = ?", id).Updates(updates).Error; updateEnvironmentErr != nil {
		return nil, fmt.Errorf("failed to update environment: %w", updateEnvironmentErr)
	}
	s.invalidateEnvironmentCache(id)
	s.NotifyRuntimeStateChanged()
	return s.GetEnvironmentByID(ctx, id)
}

func DisplayName(environmentID, storedName string) string {
	if name := strings.TrimSpace(storedName); name != "" {
		return name
	}
	id := strings.TrimSpace(environmentID)
	return kit.Ternary(id == "" || id == LocalEnvironmentID, localEnvironmentFallbackName, id)
}

func (s *EnvironmentService) GetEnvironmentByIDCached(ctx context.Context, id string) (*Environment, error) {
	key := environmentCacheKey{gen: s.environmentGens[maphash.String(environmentCacheSeed, id)%environmentCacheStripes].Load(), id: id}
	envRecord, found, err := s.environmentCache.GetOrLoad(key, func(k environmentCacheKey) (Environment, bool, error) {
		loadCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), environmentLoadTimeout)
		defer cancel()
		loaded, loadErr := s.GetEnvironmentByID(loadCtx, k.id)
		if errors.Is(loadErr, ErrEnvironmentNotFound) {
			return Environment{}, false, nil
		}
		if loadErr != nil {
			return Environment{}, false, loadErr
		}
		return *loaded, true, nil
	})
	if err != nil {
		return nil, err
	}
	if !found {
		return nil, ErrEnvironmentNotFound
	}
	return &envRecord, nil
}

func (s *EnvironmentService) invalidateEnvironmentCache(id string) {
	previous := s.environmentGens[maphash.String(environmentCacheSeed, id)%environmentCacheStripes].Add(1) - 1
	s.environmentCache.Delete(environmentCacheKey{gen: previous, id: id})
}

func (s *EnvironmentService) ListVisibleEnvironments(ctx context.Context) ([]types.Environment, error) {
	var envs []Environment
	if err := s.db.WithContext(ctx).
		Model(&Environment{}).
		Where("hidden = ?", false).
		Order("created_at asc, id asc").
		Find(&envs).Error; err != nil {
		return nil, fmt.Errorf("failed to list visible environments: %w", err)
	}

	out, mapErr := mapping.MapSlice[Environment, types.Environment](envs)
	if mapErr != nil {
		return nil, fmt.Errorf("failed to map environments: %w", mapErr)
	}

	return out, nil
}

func (s *EnvironmentService) SubscribeRuntimeChanges() (<-chan struct{}, func()) {
	w := &s.runtimeWatchers
	w.mu.Lock()
	defer w.mu.Unlock()

	w.seq++
	id := w.seq
	// Capacity 1: watchers read live state, so a second pending signal is redundant.
	ch := make(chan struct{}, 1)
	w.chans[id] = ch

	return ch, func() {
		w.mu.Lock()
		defer w.mu.Unlock()
		delete(w.chans, id)
	}
}

func (s *EnvironmentService) NotifyRuntimeStateChanged() {
	s.runtimeWatchers.mu.Lock()
	defer s.runtimeWatchers.mu.Unlock()

	for _, ch := range s.runtimeWatchers.chans {
		select {
		case ch <- struct{}{}:
		default:
		}
	}
}

func (s *EnvironmentService) ListEnabledEnvironmentIDs(ctx context.Context) ([]string, error) {
	var ids []string
	query := s.db.WithContext(ctx).Table("environments").Where("enabled = ?", true)
	if s.config != nil && !s.config.LocalDockerEnabled {
		query = query.Where("id <> ?", LocalEnvironmentID)
	}
	if err := query.Pluck("id", &ids).Error; err != nil {
		return nil, fmt.Errorf("failed to list enabled environments: %w", err)
	}
	return ids, nil
}

func (s *EnvironmentService) TestConnection(ctx context.Context, id string) (string, error) {
	if id != LocalEnvironmentID {
		return string(EnvironmentStatusError), ErrEnvironmentNotFound
	}
	if s.config != nil && !s.config.LocalDockerEnabled {
		return string(EnvironmentStatusOffline), common.ErrLocalDockerDisabled
	}
	if _, err := s.GetEnvironmentByID(ctx, id); err != nil {
		return string(EnvironmentStatusError), err
	}

	status := string(EnvironmentStatusOnline)
	var pingErr error
	reqCtx, cancel := context.WithTimeout(ctx, localPingTimeout)
	defer cancel()
	if s.dockerService == nil {
		status = string(EnvironmentStatusOffline)
		pingErr = errors.New("docker client unavailable")
	} else if _, err := s.dockerService.Call(reqCtx, dockerInternal.TimeoutDockerAPI, func(ctx context.Context, cli *mobyClient.Client) (mobyClient.PingResult, error) {
		return cli.Ping(ctx, mobyClient.PingOptions{})
	}); err != nil {
		status = string(EnvironmentStatusOffline)
		pingErr = fmt.Errorf("docker ping failed: %w", err)
	}

	if updateErr := s.updateEnvironmentStatus(ctx, id, status); updateErr != nil {
		slog.WarnContext(ctx, "Failed to persist environment status", "environmentId", id, "status", status, "error", updateErr)
	}
	return status, pingErr
}

func (s *EnvironmentService) updateEnvironmentStatus(ctx context.Context, id, status string) error {
	now := time.Now()
	updates := map[string]any{
		"status":     status,
		"updated_at": &now,
	}
	if status == string(EnvironmentStatusOnline) {
		updates["last_seen"] = &now
	}
	result := s.db.WithContext(ctx).Model(&Environment{}).
		Where("id = ?", id).
		Where("status <> ?", string(EnvironmentStatusPending)).
		Updates(updates)
	if result.Error != nil {
		return fmt.Errorf("failed to update environment status: %w", result.Error)
	}
	if result.RowsAffected == 0 {
		slog.DebugContext(ctx, "skipping status update for pending environment", "environmentId", id)
		return nil
	}
	s.invalidateEnvironmentCache(id)
	s.NotifyRuntimeStateChanged()
	return nil
}

func (s *EnvironmentService) UpdateEnvironmentHeartbeat(ctx context.Context, id string) error {
	now := time.Now()

	result := s.db.WithContext(ctx).Exec(`
		UPDATE environments
		SET last_seen = ?, status = ?, updated_at = ?
		WHERE id = ?
		AND status <> ?
		AND (status != ? OR last_seen IS NULL OR last_seen < ?)
	`, new(now), string(EnvironmentStatusOnline), new(now), id, string(EnvironmentStatusPending), string(EnvironmentStatusOnline), now.Add(-30*time.Second))

	if result.Error != nil {
		return fmt.Errorf("failed to update environment heartbeat: %w", result.Error)
	}

	if result.RowsAffected > 0 {
		s.invalidateEnvironmentCache(id)
		s.NotifyRuntimeStateChanged()
		return nil
	}

	// No row changed: the heartbeat was throttled or the environment does not exist.
	_, err := s.GetEnvironmentByIDCached(ctx, id)
	return err
}
