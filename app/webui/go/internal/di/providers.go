package di

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"log/slog"
	"strings"
	"time"
	"uuid"

	"go.uber.org/fx"

	mobyEvents "github.com/moby/moby/api/types/events"
	mobyClient "github.com/moby/moby/client"

	"kit.getarcane.app/concurrency"
	"kit.getarcane.app/docker/streams/bus"

	activityInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/activity"
	apikeyInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/apikey"
	authInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/auth"
	backupInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/backup"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	containerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/container"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	dockerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/docker"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	eventInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/event"
	gitrepoInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/gitrepo"
	imageInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/image"
	imageupdateInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/imageupdate"
	kvInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/kv"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	networkInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/network"
	projectInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/project"
	roleInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/role"
	s3Internal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/s3"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/flow"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/runs"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	systemInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/system"
	templateInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/template"
	updaterInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/updater"
	volumeInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/volume"
	webhookInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/webhook"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/agent"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/francis"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	backupEngineParams struct {
		fx.In

		Lifecycle    fx.Lifecycle
		Admission    *runs.Admission
		ImageService *imageInternal.ImageService
		Roles        *roleInternal.RoleService
		Config       *config.Config
		Docker       *dockerInternal.DockerClientService
		DB           *database.DB
	}

	volumeRepositoryParams struct {
		fx.In

		Config         *config.Config
		Docker         *dockerInternal.DockerClientService
		Engine         *backupInternal.Engine
		Settings       *settingsInternal.SettingsService
		S3Destinations *s3Internal.S3DestinationService
		RecoveryKeys   *backupInternal.RecoveryKeyStore
	}

	actorRuntimeParams struct {
		fx.In

		AppCtx          context.Context
		Config          *config.Config
		SettingsService *settingsInternal.SettingsService
		Lifecycle       fx.Lifecycle
		CancelApp       context.CancelCauseFunc
		EncryptionKey   string `name:"encryptionKey"`
	}

	workflowEngineParams struct {
		fx.In

		AppCtx      context.Context
		Runtime     *francis.Runtime
		Coordinator *runs.Coordinator
		Activities  *activityInternal.ActivityService
		Lifecycle   fx.Lifecycle
	}

	dockerClientServiceParams struct {
		fx.In

		Ctx           context.Context
		Lifecycle     fx.Lifecycle
		DB            *database.DB
		LocalSettings *settingsInternal.SettingsService
		EventService  *eventInternal.EventService
		Config        *config.Config
	}

	authMiddlewareParams struct {
		fx.In

		AuthService *authInternal.AuthService
		APIKey      *apikeyInternal.ApiKeyService
		Env         *environmentInternal.EnvironmentService
		LocalRole   *roleInternal.RoleService
		Config      *config.Config
	}

	projectModuleParams struct {
		fx.In

		Ctx          context.Context
		Scheduler    types.DynamicScheduler
		Admission    *runs.Admission
		Service      *projectInternal.ProjectService
		Activity     *activityInternal.ActivityService
		Engine       *flow.Engine
		Environments *environmentInternal.EnvironmentService
		Transport    environmentInternal.RemoteTransport
		Tunnels      *agent.TunnelRegistry
		Backups      *backupInternal.Engine
		Webhooks     *webhookInternal.WebhookService
		Volumes      *volumeInternal.VolumeService
		Networks     *networkInternal.NetworkService

		Repository     *backupInternal.VolumeRepository
		Policies       *backupInternal.Policies
		Containers     *backupInternal.Containers
		S3Destinations *s3Internal.S3DestinationService
	}

	filesystemWatcherJobParams struct {
		fx.In

		Ctx           context.Context
		Lifecycle     fx.Lifecycle
		LocalProject  *projectInternal.ProjectService
		LocalTemplate *templateInternal.TemplateService
		LocalSettings *settingsInternal.SettingsService
	}

	gitRepositoryServiceParams struct {
		fx.In

		DB               *database.DB
		Config           *config.Config
		EventService     *eventInternal.EventService
		SettingsService  *settingsInternal.SettingsService
		LocalEnvironment *environmentInternal.EnvironmentService
	}

	autoPatchJobParams struct {
		fx.In
		Engine   *flow.Engine
		Images   *imageInternal.ImageService
		Updater  *updaterInternal.UpdaterService
		Settings *settingsInternal.SettingsService
		Docker   *dockerInternal.DockerClientService
	}

	workflowRegistrar interface {
		RegisterWorkflows(*flow.Engine) error
	}
)

func provideBackupEngine(p backupEngineParams) *backupInternal.Engine {
	engine := backupInternal.NewEngine(p.Admission, p.ImageService, p.DB, func(ctx context.Context, requester types.BackupRequester) error {
		if requester.UserID == "" {
			return errors.New("requesting user unavailable")
		}
		permissions, err := p.Roles.ResolveExecutionPermissions(ctx, requester.UserID, requester.APIKeyID)
		if err != nil {
			return err
		}
		var allowed bool
		if requester.ResourceType != "" && requester.ResourceID != "" {
			allowed = permissions.AllowsResource(requester.Permission, requester.EnvironmentID, requester.ResourceType, requester.ResourceID)
		} else {
			allowed = permissions.Allows(requester.Permission, requester.EnvironmentID)
		}
		if !allowed && requester.ResourceType == authz.ResourceTypeVolume {
			allowed = projectGrantsVolume(ctx, p, permissions, requester)
		}
		if !allowed {
			return errors.New("requesting user no longer has permission for this backup")
		}
		return nil
	})
	p.Lifecycle.Append(fx.Hook{OnStop: engine.Stop})
	return engine
}

func projectGrantsVolume(ctx context.Context, p backupEngineParams, permissions *authz.PermissionSet, requester types.BackupRequester) bool {
	dockerClient, err := p.Docker.GetClient(ctx)
	if err != nil {
		return false
	}
	inspected, err := dockerClient.VolumeInspect(ctx, requester.ResourceID, mobyClient.VolumeInspectOptions{})
	if err != nil {
		return false
	}
	return middleware.RequireComposeResourcePermission(context.WithValue(ctx, middleware.ContextKeyUserPermissions, permissions), p.DB, middleware.ComposeResourceAccessInput{
		Labels:       inspected.Volume.Labels,
		EnvID:        requester.EnvironmentID,
		Permission:   requester.Permission,
		ResourceType: authz.ResourceTypeVolume,
		ResourceID:   requester.ResourceID,
		ResourceName: requester.ResourceID,
	}) == nil
}

func provideVolumeRepository(p volumeRepositoryParams) *backupInternal.VolumeRepository {
	return backupInternal.NewVolumeRepository(backupInternal.VolumeRepositoryDependencies{
		Docker:           p.Docker,
		Engine:           p.Engine,
		Settings:         p.Settings,
		S3Destinations:   p.S3Destinations,
		RecoveryKeys:     p.RecoveryKeys,
		BackupVolumeName: cmp.Or(strings.TrimSpace(p.Config.BackupVolumeName), "rosetta-backups"),
		EncryptionKey:    p.Config.EncryptionKey,
	})
}

func provideBackupContainers(dockerService *dockerInternal.DockerClientService, containers *containerInternal.ContainerService) *backupInternal.Containers {
	return &backupInternal.Containers{Docker: dockerService, Stop: containers.StopContainer, Start: containers.StartContainer}
}

func provideGitRepositoryService(p gitRepositoryServiceParams) *gitrepoInternal.GitRepositoryService {
	return gitrepoInternal.NewGitRepositoryService(gitrepoInternal.GitRepositoryServiceParams{
		DB:                    p.DB,
		WorkDir:               p.Config.ResolvedGitWorkDir(),
		EventService:          p.EventService,
		SettingsService:       p.SettingsService,
		CheckRemoteReferences: p.LocalEnvironment.CheckGitRepositoryReferences,
		QueueSync: func(ctx context.Context) {
			p.LocalEnvironment.QueueRemoteSync(ctx, "git repositories", p.LocalEnvironment.SyncRepositoriesToEnvironment)
		},
	})
}

func provideProjectModule(p projectModuleParams) (*projectInternal.Module, error) {
	module := projectInternal.New(projectInternal.ModuleParams{
		Service:  p.Service,
		Activity: p.Activity,
		Transfer: projectInternal.TransferDependencies{
			Transport:        p.Transport,
			Tunnels:          p.Tunnels,
			Backups:          p.Backups,
			RetargetWebhooks: p.Webhooks.RetargetProjectWebhooks,
			CountWebhooks:    p.Webhooks.CountProjectWebhooks,
			VolumeSizes:      p.Volumes.GetVolumeSizes,
			ArchiveVolumes:   p.Volumes.ArchiveVolumes,
			RestoreVolume:    p.Volumes.RestoreVolumeUpload,
			DeleteVolume:     p.Volumes.DeleteVolume,
			CreateVolume:     p.Volumes.CreateVolume,
			CreateNetwork:    p.Networks.CreateNetwork,
		},
		Backups: projectInternal.BackupDependencies{
			Ctx:            p.Ctx,
			Scheduler:      p.Scheduler,
			Admission:      p.Admission,
			Environments:   p.Environments,
			Engine:         p.Backups,
			Repository:     p.Repository,
			Policies:       p.Policies,
			Containers:     p.Containers,
			S3Destinations: p.S3Destinations,
			LockVolumes:    p.Volumes.LockVolumes,
		},
		StopVolumeHelper: p.Volumes.StopHelper,
	})
	if err := module.RegisterWorkflows(p.Engine); err != nil {
		return nil, err
	}
	return module, nil
}

func provideActorRuntime(p actorRuntimeParams) (*francis.Runtime, error) {
	runtime, err := francis.New(francis.Config{
		DatabaseURL: p.Config.DatabaseURL,
		Port:        p.Config.ActorPort,
	})
	if err != nil {
		return nil, err
	}
	p.Lifecycle.Append(fx.Hook{OnStart: func(ctx context.Context) error {
		if configureIdentityErr := runtime.ConfigureIdentity(p.EncryptionKey, p.SettingsService.GetSettingsConfig().InstanceID.Value); configureIdentityErr != nil {
			return configureIdentityErr
		}
		return runtime.Start(ctx, p.AppCtx, func(err error) {
			slog.ErrorContext(p.AppCtx, "Francis host failed", "error", err)
			p.CancelApp(fmt.Errorf("francis host failed: %w", err))
		})
	}, OnStop: runtime.Stop})
	return runtime, nil
}

func provideRunCoordinator(runtime *francis.Runtime, store *kvInternal.KVService, cfg *config.Config) (*runs.Coordinator, error) {
	coordinator := runs.New(store, runtime.Service(), cfg.GetLocation())
	if err := coordinator.Register(runtime); err != nil {
		return nil, err
	}
	return coordinator, nil
}

// provideWorkflowEngine stops workflow monitors during shutdown; monitoring
// starts in startJobScheduler once the actor host and HTTP listener are up.
func provideWorkflowEngine(p workflowEngineParams) (*flow.Engine, error) {
	engine, err := flow.New(p.AppCtx, p.Runtime, p.Coordinator, p.Activities)
	if err != nil {
		return nil, err
	}
	p.Lifecycle.Append(fx.Hook{OnStop: engine.Stop})
	return engine, nil
}

func provideJobScheduler(appCtx context.Context, coordinator *runs.Coordinator, cfg *config.Config) (types.JobScheduler, error) {
	return scheduler.NewJobScheduler(appCtx, coordinator, cfg.GetLocation())
}

func provideAdmissionGate(runtime *francis.Runtime) (*runs.Admission, error) {
	admission := runs.NewAdmission(runtime.Service(), uuid.New().String())
	if err := admission.Register(runtime); err != nil {
		return nil, err
	}
	return admission, nil
}

func provideTunnelRegistry(lc fx.Lifecycle) *agent.TunnelRegistry {
	registry := agent.NewTunnelRegistry()
	lc.Append(fx.Hook{OnStop: func(ctx context.Context) error {
		stopCtx, cancel := context.WithTimeout(ctx, 2*time.Second)
		defer cancel()
		return registry.Stop(stopCtx)
	}})
	return registry
}

func provideDockerClientService(p dockerClientServiceParams) *dockerInternal.DockerClientService {
	service := dockerInternal.NewDockerClientService(p.Ctx, p.DB, p.LocalSettings, dockerInternal.ClientServiceOptions{
		EventBus: bus.Config{OnDrop: func(message mobyEvents.Message) {
			// Overflow is recovered synchronously, applying backpressure instead of losing log entries.
			p.EventService.RecordDockerEvent(p.Ctx, message)
		}},
		LocalDockerDisabled: !p.Config.LocalDockerEnabled,
	})
	var stopStream, stopLog func(context.Context) error
	var unsubscribe func()
	p.Lifecycle.Append(fx.Hook{
		OnStart: func(startCtx context.Context) error {
			run, cleanup := p.EventService.SubscribeDockerEvents(service.EventBus())
			unsubscribe = cleanup
			stopLog = concurrency.Supervise(p.Ctx, concurrency.SuperviseConfig{
				Run:  run,
				Name: "Docker event log",
			}).Stop
			if !service.LocalDockerEnabled() {
				return nil
			}
			stopStream = concurrency.Supervise(p.Ctx, concurrency.SuperviseConfig{
				Run: func(runCtx context.Context) error {
					service.WatchEvents(runCtx)
					return nil
				},
				Name: "Docker event watcher",
			}).Stop
			return nil
		},
		OnStop: func(stopCtx context.Context) error {
			var err error
			if stopStream != nil {
				err = stopStream(stopCtx)
			}
			if stopLog != nil {
				err = errors.Join(err, stopLog(stopCtx))
			}
			if unsubscribe != nil {
				unsubscribe()
			}
			service.Close()
			return err
		},
	})
	return service
}

func provideWithWorkflows[P any, S workflowRegistrar](ctor func(P) S) func(P, *flow.Engine) (S, error) {
	return func(p P, engine *flow.Engine) (S, error) {
		service := ctor(p)
		if err := service.RegisterWorkflows(engine); err != nil {
			var zero S
			return zero, err
		}
		return service, nil
	}
}

func provideAutoPatchJob(p autoPatchJobParams) (*flow.Job, error) {
	if err := p.Images.RegisterWorkflows(p.Engine, p.Updater.DeployPatches); err != nil {
		return nil, err
	}
	return scheduler.NewAutoPatchJob(p.Engine, p.Images, p.Settings, p.Docker), nil
}

func provideUpdaterService(p updaterInternal.UpdaterServiceParams, engine *flow.Engine) (*updaterInternal.UpdaterService, error) {
	service, err := updaterInternal.NewUpdaterService(p)
	if err != nil {
		return nil, err
	}
	if registerWorkflowsErr := service.RegisterWorkflows(engine); registerWorkflowsErr != nil {
		return nil, registerWorkflowsErr
	}
	return service, nil
}

func provideAuthMiddleware(p authMiddlewareParams) *authInternal.AuthMiddleware {
	return authInternal.NewAuthMiddleware(p.AuthService, p.Config).
		WithApiKeyValidator(p.APIKey).
		WithEnvironmentAccessTokenResolver(p.Env).
		WithPermissionResolver(p.LocalRole)
}

func provideFilesystemWatcherJob(p filesystemWatcherJobParams) (
	*scheduler.FilesystemWatcherJob,
	error,
) {
	job, err := scheduler.NewFilesystemWatcherJob(p.Ctx, p.LocalProject, p.LocalTemplate, p.LocalSettings)
	if err != nil {
		return nil, err
	}
	var stop func(context.Context) error
	p.Lifecycle.Append(fx.Hook{
		OnStart: func(context.Context) error {
			stop = concurrency.Supervise(p.Ctx, concurrency.SuperviseConfig{
				Run:  job.Supervise,
				Name: "filesystem watcher",
			}).Stop
			slog.InfoContext(p.Ctx, "Filesystem watcher job registered")
			return nil
		},
		OnStop: func(stopCtx context.Context) error {
			var stopWorkerErr error
			if stop != nil {
				stopWorkerErr = stop(stopCtx)
			}
			return errors.Join(stopWorkerErr, job.Stop(stopCtx))
		},
	})
	return job, nil
}

func provideImageUpdateService(lc fx.Lifecycle, p imageupdateInternal.ImageUpdateServiceParams, engine *flow.Engine) (*imageupdateInternal.ImageUpdateService, error) {
	service := imageupdateInternal.NewImageUpdateService(p)
	if err := service.RegisterWorkflows(engine); err != nil {
		return nil, err
	}
	lc.Append(fx.Hook{OnStop: service.Stop})
	return service, nil
}

func provideVolumeService(lc fx.Lifecycle, p volumeInternal.VolumeServiceParams, engine *flow.Engine) (*volumeInternal.VolumeService, error) {
	service := volumeInternal.NewVolumeService(p)
	if err := service.RegisterWorkflows(engine); err != nil {
		return nil, err
	}
	lc.Append(fx.Hook{OnStop: func(ctx context.Context) error {
		cleanupCtx, cancel := context.WithTimeout(ctx, 2*time.Second)
		defer cancel()
		service.CleanupHelperContainers(cleanupCtx)
		return nil
	}})
	return service, nil
}

func provideSystemService(
	p systemInternal.SystemServiceParams,
	environments *environmentInternal.EnvironmentService,
	engine *flow.Engine,
) (*systemInternal.SystemService, error) {
	service := systemInternal.NewSystemService(p)
	if err := service.RegisterWorkflows(engine, environments); err != nil {
		return nil, err
	}
	return service, nil
}
