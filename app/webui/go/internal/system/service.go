package system

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"log/slog"
	"strings"
	"sync"
	"time"

	"go.uber.org/fx"
	"golang.org/x/sync/errgroup"
	"gorm.io/gorm"

	mobyContainer "github.com/moby/moby/api/types/container"
	mobyMount "github.com/moby/moby/api/types/mount"
	mobyClient "github.com/moby/moby/client"

	kit "kit.getarcane.app"
	"kit.getarcane.app/concurrency"
	"kit.getarcane.app/docker"
	"kit.getarcane.app/updater"
	"kit.getarcane.app/updater/labels"

	activityInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/activity"
	backupInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/backup"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	containerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/container"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	dockerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/docker"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	eventInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/event"
	imageupdateInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/imageupdate"
	networkInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/network"
	projectInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/project"
	registryInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/registry"
	s3Internal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/s3"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/flow"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/runs"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	systembackup "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/system/children/backup"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/system/children/host"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/system/children/prune"
	versionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/version"
	volumeInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/volume"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/activity"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/containerlabel"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/francis"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/pagination"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/vuln"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	SystemService struct {
		db               *database.DB
		dockerService    *dockerInternal.DockerClientService
		containerService *containerInternal.ContainerService
		settingsService  *settingsInternal.SettingsService
		activityService  *activityInternal.ActivityService

		prune  *prune.Service
		backup *systembackup.Service
		host   *host.Service
	}

	SystemServiceParams struct {
		fx.In

		DB                 *database.DB
		DockerService      *dockerInternal.DockerClientService
		ContainerService   *containerInternal.ContainerService
		ImageUpdateService *imageupdateInternal.ImageUpdateService
		VolumeService      *volumeInternal.VolumeService
		NetworkService     *networkInternal.NetworkService
		SettingsService    *settingsInternal.SettingsService
		ActivityService    *activityInternal.ActivityService
		VersionService     *versionInternal.VersionService
		EventService       *eventInternal.EventService
		ProjectService     *projectInternal.ProjectService
		RegistryService    *registryInternal.ContainerRegistryService
		BackupEngine       *backupInternal.Engine
		BackupRepository   *backupInternal.VolumeRepository
		S3Destinations     *s3Internal.S3DestinationService
		RecoveryKeys       *backupInternal.RecoveryKeyStore
		Policies           *backupInternal.Policies
		Actors             *francis.Runtime
		Config             *config.Config
		SettingsEnv        settingsInternal.Env
		Ctx                context.Context
		Scheduler          types.DynamicScheduler
		Admission          *runs.Admission
	}

	startMatchingContainersOptions struct {
		ShouldStart    func(mobyContainer.Summary) bool
		Action         func(context.Context, string) error
		ActivityType   types.ActivityType
		ActionName     string
		ResourceName   string
		StartMessage   string
		SuccessMessage string
	}
)

const (
	systemBackupHistoryUnion = "SELECT id, size, created_at, status, trigger, destination, '' AS format, local_snapshot_id, " +
		"remote_snapshot_id, '' AS remote_instance_id, s3_destination_id, policy_id, error, 'system' AS type, 'system' AS " +
		"resource_type, 'Arcane' AS resource_name, '' AS resource_id, FALSE AS resource_missing FROM system_backup_runs UNION ALL SELECT id, size, " +
		"created_at, status, trigger, destination, format, local_snapshot_id, remote_snapshot_id, COALESCE(remote_instance_id, '') AS remote_instance_id, " +
		"s3_destination_id, policy_id, error, 'volume' AS type, 'volume' AS resource_type, volume_name AS resource_name, " +
		"'' AS resource_id, FALSE AS resource_missing FROM volume_backups UNION ALL " +
		"SELECT id, size, created_at, status, trigger, destination, '' AS format, local_snapshot_id, remote_snapshot_id, COALESCE(remote_instance_id, '') AS remote_instance_id, " +
		"s3_destination_id, policy_id, error, 'project' AS type, 'project' AS resource_type, project_name AS resource_name, " +
		"project_id AS resource_id, NOT EXISTS (SELECT 1 FROM projects WHERE projects.id = project_backups.project_id) AS resource_missing " +
		"FROM project_backups"
)

func NewSystemService(p SystemServiceParams) *SystemService {
	s := &SystemService{
		db:               p.DB,
		dockerService:    p.DockerService,
		containerService: p.ContainerService,
		settingsService:  p.SettingsService,
		activityService:  p.ActivityService,
		prune: prune.NewService(prune.ServiceParams{
			Location:           p.Config.GetLocation(),
			DockerService:      p.DockerService,
			ActivityService:    p.ActivityService,
			ImageUpdateService: p.ImageUpdateService,
			VolumeService:      p.VolumeService,
			NetworkService:     p.NetworkService,
		}),
	}
	s.host = host.NewService(host.ServiceParams{
		Ctx:             p.Ctx,
		SettingsService: p.SettingsService,
	})
	s.backup = systembackup.NewService(systembackup.Dependencies{
		Store:                 s.backupStore(),
		DB:                    p.DB,
		Policies:              p.Policies,
		SQLDB:                 p.DB.DB.DB,
		ActorStore:            p.Actors.Store,
		Docker:                p.DockerService,
		Volumes:               p.VolumeService,
		Engine:                p.BackupEngine,
		Repository:            p.BackupRepository,
		S3Destinations:        p.S3Destinations,
		Activity:              p.ActivityService,
		Settings:              p.SettingsService,
		Config:                p.Config,
		SettingsEnv:           p.SettingsEnv,
		RecoveryKeys:          p.RecoveryKeys,
		ResolveRuntimeOptions: resolveUpgraderRuntimeOptions,
		Ctx:                   p.Ctx,
		Scheduler:             p.Scheduler,
		Admission:             p.Admission,
		ProjectFolders:        p.ProjectService.ProjectFolders,
	})
	return s
}

func (s *SystemService) RegisterWorkflows(engine *flow.Engine, environments *environmentInternal.EnvironmentService) error {
	return s.backup.RegisterWorkflows(engine, environments)
}

func (s *SystemService) ReconcileInterruptedBackups(ctx context.Context, protectedIDs ...string) error {
	query := s.db.WithContext(ctx).Model(&SystemBackupRun{}).Where("status = ?", SystemBackupStatusRunning)
	if len(protectedIDs) > 0 {
		query = query.Where("id NOT IN ?", protectedIDs)
	}
	if err := query.Updates(map[string]any{"status": SystemBackupStatusFailed, "error": "Backup interrupted by application restart"}).Error; err != nil {
		return err
	}
	return s.backup.WatchAcceptedBackups(ctx)
}

func (s *SystemService) PruneLocalBackupRepository(ctx context.Context) error {
	return s.backup.PruneLocalRepository(ctx)
}

func (s *SystemService) RegisterBackupJobOnStartup(ctx context.Context) {
	s.backup.RegisterBackupJobOnStartup(ctx)
}

func (s *SystemService) PruneScheduled(ctx context.Context, environmentID string, req types.PruneAllRequest) (*types.PruneAllResult, bool, error) {
	return s.prune.PruneScheduled(ctx, environmentID, req)
}

func (s *SystemService) ReconcileScheduledPrune(ctx context.Context, previous types.SchedulerRun) (types.SchedulerOutcome, error) {
	return s.prune.ReconcileScheduledPrune(ctx, previous)
}

func (s *SystemService) TriggerUpgradeViaCLI(_ context.Context, _ types.Actor, _ updater.SelfUpdateTarget) (string, error) {
	return "", errors.New("self-upgrade is disabled on Android host builds")
}

func (s *SystemService) ResumeUpgradeJobOnStartup(_ context.Context) {}

func (s *SystemService) RunUpgradeStreamProducer(ctx context.Context, _ chan<- types.UpgradeJob) {
	<-ctx.Done()
}

func (s *SystemService) PruneUpgradeLogs(_ context.Context, _ string, _ time.Time) (int, error) {
	return 0, nil
}

// HostStats samples host resources; cpuUsage comes from the caller, which owns the CPU sampling window.
func (s *SystemService) HostStats(ctx context.Context, cpuUsage float64) types.SystemStats {
	return s.host.Collect(ctx, cpuUsage)
}

func (s *SystemService) StartAllContainers(ctx context.Context, environmentID string) (*types.ContainerActionResult, error) {
	return s.performBatchContainerAction(ctx, environmentID, startMatchingContainersOptions{
		ActivityType:   types.ActivityTypeContainerStart,
		ActionName:     "start",
		ResourceName:   "All containers",
		StartMessage:   "Starting all containers",
		SuccessMessage: "Started all containers",
		ShouldStart: func(c mobyContainer.Summary) bool {
			return (c.State == mobyContainer.StateExited || c.State == mobyContainer.StateCreated) &&
				!strings.EqualFold(c.Labels[containerlabel.InternalResourceLabel], "true")
		},
		Action: func(ctx context.Context, id string) error {
			return s.containerService.StartContainer(ctx, id, types.SystemUser)
		},
	})
}

func (s *SystemService) StartAllStoppedContainers(ctx context.Context, environmentID string) (*types.ContainerActionResult, error) {
	return s.performBatchContainerAction(ctx, environmentID, startMatchingContainersOptions{
		ActivityType:   types.ActivityTypeContainerStart,
		ActionName:     "start",
		ResourceName:   "Stopped containers",
		StartMessage:   "Starting stopped containers",
		SuccessMessage: "Started stopped containers",
		ShouldStart: func(c mobyContainer.Summary) bool {
			return c.State == mobyContainer.StateExited && !strings.EqualFold(c.Labels[containerlabel.InternalResourceLabel], "true")
		},
		Action: func(ctx context.Context, id string) error {
			return s.containerService.StartContainer(ctx, id, types.SystemUser)
		},
	})
}

func (s *SystemService) StopAllContainers(ctx context.Context, environmentID string) (*types.ContainerActionResult, error) {
	return s.performBatchContainerAction(ctx, environmentID, startMatchingContainersOptions{
		ActivityType:   types.ActivityTypeContainerStop,
		ActionName:     "stop",
		ResourceName:   "All containers",
		StartMessage:   "Stopping all containers",
		SuccessMessage: "Stopped all containers",
		ShouldStart: func(c mobyContainer.Summary) bool {
			return !labels.IsArcaneContainer(c.Labels) && !strings.EqualFold(c.Labels[containerlabel.InternalResourceLabel], "true")
		},
		Action: func(ctx context.Context, id string) error {
			return s.containerService.StopContainer(ctx, id, types.SystemUser)
		},
	})
}

func (s *SystemService) performBatchContainerAction(ctx context.Context, environmentID string, opts startMatchingContainersOptions) (*types.ContainerActionResult, error) {
	localActivity, err := s.activityService.StartActivity(ctx, activityInternal.StartActivityRequest{
		EnvironmentID: environmentID,
		Type:          opts.ActivityType,
		ResourceType:  new("system"),
		ResourceName:  &opts.ResourceName,
		Step:          opts.StartMessage,
		LatestMessage: opts.StartMessage,
		Metadata:      database.JSON{"scope": opts.ResourceName},
	})
	if err != nil {
		slog.DebugContext(ctx, "failed to start system container activity", "type", opts.ActivityType, "error", err)
	}
	activityID := kit.Ternary(err != nil, "", kit.FromPtr(localActivity).ID)
	ctx = s.activityService.Track(ctx, activityID)

	var mu sync.Mutex
	var processed, failed, errs []string
	containers, _, _, _, listErr := s.dockerService.GetAllContainers(ctx)
	if listErr != nil {
		errs = append(errs, fmt.Sprintf("Failed to list containers: %v", listErr))
	} else {
		g, groupCtx := errgroup.WithContext(ctx)
		g.SetLimit(5)
		for _, c := range containers {
			if !opts.ShouldStart(c) {
				continue
			}
			g.Go(func() (workerErr error) {
				defer concurrency.RecoverToError(&workerErr, "system info worker")
				actionErr := opts.Action(groupCtx, c.ID)
				mu.Lock()
				defer mu.Unlock()
				if actionErr != nil {
					failed = append(failed, c.ID)
					errs = append(errs, fmt.Sprintf("Failed to %s container %s: %v", opts.ActionName, c.ID, actionErr))
					return nil
				}
				processed = append(processed, c.ID)
				return nil
			})
		}
		_ = g.Wait()
	}

	result := &types.ContainerActionResult{
		Success:    len(errs) == 0,
		Started:    kit.Ternary(opts.ActionName == "start", processed, nil),
		Stopped:    kit.Ternary(opts.ActionName == "start", nil, processed),
		Failed:     failed,
		Errors:     errs,
		ActivityID: kit.NonZeroPtr(strings.TrimSpace(activityID)),
	}
	if activityID != "" {
		_, completeErr := s.activityService.CompleteActivity(
			activity.ActivityRuntimeContext(ctx, nil),
			activityID,
			kit.Ternary(len(errs) > 0, types.ActivityStatusFailed, types.ActivityStatusSuccess),
			kit.Ternary(len(errs) > 0, strings.Join(errs, "; "), opts.SuccessMessage),
			kit.Ternary(len(errs) > 0, new(strings.Join(errs, "; ")), nil),
		)
		if completeErr != nil {
			slog.DebugContext(ctx, "failed to complete system container activity", "activityId", activityID, "error", completeErr)
		}
	}
	return result, listErr
}

func (s *SystemService) PingDocker(ctx context.Context) error {
	_, err := s.dockerService.Call(ctx, dockerInternal.TimeoutDockerAPI, func(ctx context.Context, cli *mobyClient.Client) (mobyClient.PingResult, error) {
		return cli.Ping(ctx, mobyClient.PingOptions{})
	})
	return err
}

func (s *SystemService) GetDockerInfo(ctx context.Context) (types.DockerInfo, error) {
	serverVersion, err := s.dockerService.Call(ctx, dockerInternal.TimeoutDockerAPI, func(ctx context.Context, cli *mobyClient.Client) (mobyClient.ServerVersionResult, error) {
		return cli.ServerVersion(ctx, mobyClient.ServerVersionOptions{})
	})
	if err != nil {
		return types.DockerInfo{}, fmt.Errorf("failed to get Docker version: %w", err)
	}

	infoResult, err := s.dockerService.Call(ctx, dockerInternal.TimeoutDockerAPI, func(ctx context.Context, cli *mobyClient.Client) (mobyClient.SystemInfoResult, error) {
		return cli.Info(ctx, mobyClient.InfoOptions{})
	})
	if err != nil {
		return types.DockerInfo{}, err
	}
	info := infoResult.Info

	var gitCommit, goVersion, buildTime string
	for _, component := range serverVersion.Components {
		for key, value := range component.Details {
			switch strings.ToLower(key) {
			case "gitcommit":
				gitCommit = cmp.Or(gitCommit, value)
			case "goversion":
				goVersion = cmp.Or(goVersion, value)
			case "buildtime":
				buildTime = cmp.Or(buildTime, value)
			}
		}
	}

	return types.DockerInfo{
		Success:    true,
		APIVersion: serverVersion.APIVersion,
		GitCommit:  gitCommit,
		GoVersion:  goVersion,
		Os:         serverVersion.Os,
		Arch:       serverVersion.Arch,
		BuildTime:  buildTime,
		Info:       info,
	}, nil
}

func resolveUpgraderRuntimeOptions(
	ctx context.Context,
	dockerHost string,
	currentContainer *mobyContainer.InspectResponse,
	discoverHostPath func(context.Context, string) (string, error),
	isRunningInDocker func() bool,
	selectReachableNetwork func(context.Context, *mobyContainer.InspectResponse, string) string,
) ([]string, []mobyMount.Mount, mobyContainer.NetworkMode, error) {
	scheme, socketPath, err := vuln.ParseDockerHost(dockerHost)
	if err != nil {
		return nil, nil, "", fmt.Errorf("resolve docker host %q: %w", dockerHost, err)
	}

	// The upgrader must reach the tcp DOCKER_HOST, so prefer a network the
	// daemon proxy is actually on over the plain auto heuristic (#3533).
	if scheme != "unix" && selectReachableNetwork != nil {
		return vuln.BuildDockerHostEnv(dockerHost), nil, mobyContainer.NetworkMode(selectReachableNetwork(ctx, currentContainer, dockerHost)), nil
	}
	if scheme != "unix" {
		return vuln.BuildDockerHostEnv(dockerHost), nil, mobyContainer.NetworkMode(docker.SelectAutoNetworkMode(currentContainer)), nil
	}

	socketSource, err := vuln.ResolveUnixSocketSource(
		ctx,
		socketPath,
		discoverHostPath,
		isRunningInDocker,
	)
	if err != nil {
		return nil, nil, "", fmt.Errorf("resolve unix socket source: %w", err)
	}

	return vuln.BuildDockerHostEnv(dockerHost), []mobyMount.Mount{{
		Type:   mobyMount.TypeBind,
		Source: socketSource,
		Target: socketPath,
	}}, "", nil
}

func (s *SystemService) backupStore() systembackup.Store {
	toModel := func(dto *types.SystemBackupRun) SystemBackupRun {
		return SystemBackupRun{ //exhaustruct:enforce
			BaseModel: database.BaseModel{
				ID:        dto.ID,
				CreatedAt: time.Time{},
				UpdatedAt: nil,
			},
			Size:              dto.Size,
			CreatedAt:         dto.CreatedAt,
			Status:            SystemBackupStatus(dto.Status),
			Trigger:           SystemBackupTrigger(dto.Trigger),
			Destination:       dto.Destination,
			LocalSnapshotID:   dto.LocalSnapshotID,
			RemoteSnapshotID:  dto.RemoteSnapshotID,
			S3DestinationID:   dto.S3DestinationID,
			S3DestinationName: dto.S3DestinationName,
			PolicyID:          dto.PolicyID,
			Error:             dto.Error,
		}
	}
	return systembackup.Store{
		CreateRun: func(ctx context.Context, dto *types.SystemBackupRun) error {
			run := toModel(dto)
			if err := s.db.WithContext(ctx).Create(&run).Error; err != nil {
				return err
			}
			*dto = types.SystemBackupRun{ //exhaustruct:enforce
				RemoteAvailable:   dto.RemoteAvailable,
				ActivityID:        dto.ActivityID,
				ID:                run.ID,
				Size:              dto.Size,
				CreatedAt:         run.CreatedAt,
				Status:            dto.Status,
				Trigger:           dto.Trigger,
				Destination:       dto.Destination,
				LocalSnapshotID:   dto.LocalSnapshotID,
				RemoteSnapshotID:  dto.RemoteSnapshotID,
				S3DestinationID:   dto.S3DestinationID,
				S3DestinationName: dto.S3DestinationName,
				PolicyID:          dto.PolicyID,
				Error:             dto.Error,
			}
			return nil
		},
		SaveRun: func(ctx context.Context, dto *types.SystemBackupRun) error {
			return s.db.WithContext(ctx).Save(new(toModel(dto))).Error
		},
		FailRun: func(ctx context.Context, id, message string) error {
			return s.db.WithContext(ctx).Model(&SystemBackupRun{}).Where("id = ?", id).Updates(map[string]any{"status": SystemBackupStatusFailed, "error": message}).Error
		},
		DeleteRun: func(ctx context.Context, id string) error {
			return s.db.WithContext(ctx).Where("id = ?", id).Delete(&SystemBackupRun{}).Error
		},
		Run: func(ctx context.Context, id string) (*types.SystemBackupRun, error) {
			var run SystemBackupRun
			if err := s.db.WithContext(ctx).Where("id = ?", id).First(&run).Error; err != nil {
				if errors.Is(err, gorm.ErrRecordNotFound) {
					return nil, common.Classify(common.ErrNotFound, errors.New("system backup not found"))
				}
				return nil, err
			}
			return new(run.ToDTO()), nil
		},
		ListRuns: func(ctx context.Context, params pagination.QueryParams) ([]types.SystemBackupRun, pagination.Response, error) {
			var records []SystemBackupRun
			query := s.db.WithContext(ctx).Model(&SystemBackupRun{})
			if term := strings.TrimSpace(params.Search); term != "" {
				pattern := "%" + term + "%"
				query = query.Where("status LIKE ? OR trigger LIKE ? OR destination LIKE ? OR error LIKE ?", pattern, pattern, pattern, pattern)
			}
			response, err := pagination.PaginateAndSortDB(params, query, &records)
			if err != nil {
				return nil, pagination.Response{}, err
			}
			result := make([]types.SystemBackupRun, len(records))
			for i := range records {
				result[i] = records[i].ToDTO()
			}
			return result, response, nil
		},
		ExpiredRunIDs: func(ctx context.Context, policyID string, keep int) ([]string, error) {
			return backupInternal.ExpiredRunIDs(ctx, s.db, "system_backup_runs", policyID, keep)
		},
		ExpiredUnmanagedRunIDs: func(ctx context.Context, sweep types.UnmanagedBackupSweep) ([]string, error) {
			var orphanedIDs []string
			if err := s.db.WithContext(ctx).Model(&SystemBackupRun{}).
				Where("status <> ? AND trigger NOT IN ? AND COALESCE(policy_id, '') <> ''", SystemBackupStatusRunning,
					[]SystemBackupTrigger{SystemBackupTriggerSafety, SystemBackupTriggerManual}).
				Where("policy_id NOT IN (?)", s.db.Model(&backupInternal.Policy{}).Where("subject_kind = ?", backupInternal.PolicySystem).Select("id")).
				Pluck("id", &orphanedIDs).Error; err != nil {
				return nil, fmt.Errorf("failed to load orphaned system backups: %w", err)
			}
			return backupInternal.ExpiredUnmanagedRunIDs(ctx, s.db, "system_backup_runs", orphanedIDs, sweep)
		},
		RunsByID: func(ctx context.Context, ids []string) ([]*types.SystemBackupRun, error) {
			var records []SystemBackupRun
			if err := s.db.WithContext(ctx).Where("id IN ?", ids).Find(&records).Error; err != nil {
				return nil, err
			}
			result := make([]*types.SystemBackupRun, len(records))
			for i := range records {
				result[i] = new(records[i].ToDTO())
			}
			return result, nil
		},
		LatestPolicyRun: func(ctx context.Context, policyID string) (*types.SystemBackupRun, error) {
			var run SystemBackupRun
			err := s.db.WithContext(ctx).Where("policy_id = ?", policyID).Order("created_at DESC").First(&run).Error
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return nil, nil
			}
			if err != nil {
				return nil, err
			}
			return new(run.ToDTO()), nil
		},
		RemoteSnapshotIDs: func(ctx context.Context, destinationID string) ([]string, error) {
			var ids []string
			err := s.db.WithContext(ctx).Model(&SystemBackupRun{}).
				Where("s3_destination_id = ? AND remote_snapshot_id <> ''", destinationID).
				Pluck("remote_snapshot_id", &ids).Error
			return ids, err
		},
		LocalSnapshotIDs: func(ctx context.Context) ([]string, error) {
			var ids []string
			err := s.db.WithContext(ctx).Model(&SystemBackupRun{}).Where("local_snapshot_id <> ''").Pluck("local_snapshot_id", &ids).Error
			return ids, err
		},
		CountRuns: func(ctx context.Context) (int64, error) {
			var count int64
			err := s.db.WithContext(ctx).Model(&SystemBackupRun{}).Count(&count).Error
			return count, err
		},
		CountLocalRuns: func(ctx context.Context) (int64, error) {
			var count int64
			err := s.db.WithContext(ctx).Model(&SystemBackupRun{}).Where("local_snapshot_id <> ''").Count(&count).Error
			return count, err
		},
		CountVolumeRepositoryRuns: func(ctx context.Context) (int64, error) {
			var volumeRuns, projectRuns int64
			err := errors.Join(
				s.db.WithContext(ctx).Model(&volumeInternal.VolumeBackup{}).Where("format = ?", volumeInternal.VolumeBackupFormatRustic).Count(&volumeRuns).Error,
				s.db.WithContext(ctx).Table("project_backups").Count(&projectRuns).Error,
			)
			return volumeRuns + projectRuns, err
		},
		CountRunningVolumeBackups: func(ctx context.Context) (int64, error) {
			var volumeRuns, projectRuns int64
			err := errors.Join(
				s.db.WithContext(ctx).Model(&volumeInternal.VolumeBackup{}).Where("status = ?", volumeInternal.VolumeBackupStatusRunning).Count(&volumeRuns).Error,
				s.db.WithContext(ctx).Table("project_backups").Where("status = ?", types.VolumeBackupStatusRunning).Count(&projectRuns).Error,
			)
			return volumeRuns + projectRuns, err
		},
		ListHistory: func(ctx context.Context, params pagination.QueryParams) ([]types.SystemVolumeBackupHistoryEntry, pagination.Response, error) {
			query := s.db.WithContext(ctx).Table("(?) AS backup_history", s.db.Raw(systemBackupHistoryUnion))
			if term := strings.TrimSpace(params.Search); term != "" {
				pattern := "%" + term + "%"
				query = query.Where("id LIKE ? OR status LIKE ? OR trigger LIKE ? OR destination LIKE ? OR COALESCE(error, '') LIKE ? OR "+
					"resource_name LIKE ? OR resource_type LIKE ? OR type LIKE ?",
					pattern, pattern, pattern, pattern, pattern, pattern, pattern, pattern,
				)
			}
			query = pagination.ApplyFilter(query, "type", params.Filters["type"])
			query = pagination.ApplyFilter(query, "resource_type", params.Filters["resourceType"])
			query = pagination.ApplyFilter(query, "status", params.Filters["status"])
			var history []types.SystemVolumeBackupHistoryEntry
			page, err := pagination.PaginateAndSortDB(pagination.QueryParams{
				SearchQuery: params.SearchQuery,
				SortParams: pagination.SortParams{
					Sort:  cmp.Or(params.Sort, "createdAt"),
					Order: kit.Ternary(params.Sort == "", pagination.SortDesc, params.Order),
				},
				Params:  params.Params,
				Filters: params.Filters,
			}, query, &history)
			return history, page, err
		},
	}
}
