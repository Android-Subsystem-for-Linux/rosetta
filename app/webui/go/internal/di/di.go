package di

import (
	"context"

	"go.uber.org/fx"

	activityInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/activity"
	apikeyInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/apikey"
	appimagesInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/appimages"
	authInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/auth"
	backupInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/backup"
	buildInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/build"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	containerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/container"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	diagnosticsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/diagnostics"
	dockerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/docker"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	eventInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/event"
	gitopsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/gitops"
	gitrepoInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/gitrepo"
	groupInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/group"
	healthInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/health"
	imageInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/image"
	imageupdateInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/imageupdate"
	jobInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/job"
	kvInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/kv"
	metricsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/metrics"
	networkInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/network"
	notificationInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/notification"
	portInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/port"
	projectInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/project"
	registryInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/registry"
	roleInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/role"
	s3Internal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/s3"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler"
	sessionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/session"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	systemInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/system"
	templateInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/template"
	updaterInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/updater"
	uploadInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/upload"
	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	variableInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/variable"
	versionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/version"
	volumeInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/volume"
	vulnerabilityInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/vulnerability"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/activity"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/resources"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

var (
	ActorOptions = fx.Options(
		fx.Provide(provideActorRuntime, provideRunCoordinator),
		fx.Provide(provideAdmissionGate),
		fx.Provide(fx.Annotate(provideJobScheduler, fx.As(fx.Self()), fx.As(new(types.DynamicScheduler)), fx.As(new(types.JobController)))),
		fx.Provide(provideWorkflowEngine),
	)

	ServiceOptions = fx.Options(
		fx.Supply(resources.FS),
		fx.Provide(
			fx.Annotate(activityInternal.NewActivityService, fx.As(fx.Self()), fx.As(new(activity.Service))),
			fx.Annotate(eventInternal.NewEventService, fx.OnStop(func(ctx context.Context, service *eventInternal.EventService) error { return service.Stop(ctx) })),
			jobInternal.NewJobService,
			fx.Annotate(roleInternal.NewRoleService, fx.OnStop((*roleInternal.RoleService).Stop)),
			fx.Annotate(apikeyInternal.NewApiKeyService, fx.OnStop((*apikeyInternal.ApiKeyService).Stop)),
			fx.Annotate(
				func(db *database.DB, roles *roleInternal.RoleService, settingsService *settingsInternal.SettingsService) *userInternal.UserService {
					return userInternal.NewUserService(userInternal.UserServiceParams{
						DB:                   db,
						RoleService:          roles,
						SettingsService:      settingsService,
						RevokeSessionsExcept: sessionInternal.RevokeAllUserSessionsExceptInDB,
					})
				},
				fx.OnStop((*userInternal.UserService).Stop),
			),
			kvInternal.NewKVService,
			sessionInternal.NewSessionService,
			environmentInternal.NewLister,
			environmentInternal.NewEnvironmentService,
			notificationInternal.NewNotificationService,
			fx.Annotate(provideWithWorkflows(vulnerabilityInternal.NewVulnerabilityService), fx.As(fx.Self()), fx.As(new(vulnerabilityInternal.ImageScanner))),
			provideImageUpdateService,
			imageInternal.NewImageService,
			buildInternal.NewBuildService,
			projectInternal.NewLifecycleService,
			containerInternal.NewContainerService,
			networkInternal.NewNetworkService,
			portInternal.NewPortService,
			metricsInternal.NewMetricsService,
			templateInternal.NewTemplateService,
			provideSystemService,
			diagnosticsInternal.NewDiagnosticsService,
			provideWithWorkflows(gitopsInternal.NewGitOpsSyncService),
			variableInternal.NewVariableService,
			backupInternal.NewRecoveryKeyStore,
			backupInternal.NewPolicies,
			uploadInternal.NewUploadService,
			healthInternal.NewService,
			fx.Annotate(authInternal.NewTokenCache, fx.OnStop((*authInternal.TokenCache).Stop)),
			authInternal.NewAuthService,
			settingsInternal.NewSettingsSearchService,
			fx.Annotate(settingsInternal.NewSettingsService, fx.OnStop(func(ctx context.Context, service *settingsInternal.SettingsService) error { return service.Stop(ctx) })),
			provideVolumeService,
			groupInternal.NewGroupService,
			appimagesInternal.NewApplicationImagesService,
		),
		fx.Provide(
			provideDockerClientService,
			func(
				db *database.DB,
				localSettings *settingsInternal.SettingsService,
				localEvent *eventInternal.EventService,
				localImage *imageInternal.ImageService,
				localDocker *dockerInternal.DockerClientService,
				localBuild *buildInternal.BuildService,
				lifecycleService *projectInternal.LifecycleService,
				localKv *kvInternal.KVService,
				localRegistry *registryInternal.ContainerRegistryService,
				localUploads *uploadInternal.UploadService,
				cfg *config.Config,
			) *projectInternal.ProjectService {
				return projectInternal.NewProjectService(projectInternal.ProjectServiceParams{
					DB:                       db,
					SettingsService:          localSettings,
					EventService:             localEvent,
					ImageService:             localImage,
					DockerService:            localDocker,
					BuildService:             localBuild,
					LifecycleService:         lifecycleService,
					ContainerRegistryService: localRegistry,
					Uploads:                  localUploads,
					Config:                   cfg,
					KVService:                localKv,
				})
			},
			provideBackupEngine,
			provideVolumeRepository,
			provideBackupContainers,
			func() *versionInternal.VersionService {
				return versionInternal.NewVersionService(versionInternal.VersionServiceParams{
					AppVersion: config.Version,
					Revision:   config.Revision,
				})
			},
			provideGitRepositoryService,
			func(db *database.DB) *s3Internal.S3DestinationService {
				return s3Internal.NewS3DestinationService(s3Internal.S3DestinationServiceParams{
					DB: db,
				})
			},
			func(
				db *database.DB,
				localDocker *dockerInternal.DockerClientService,
				kvService *kvInternal.KVService,
				settingsService *settingsInternal.SettingsService,
			) *registryInternal.ContainerRegistryService {
				return registryInternal.NewContainerRegistryService(registryInternal.ContainerRegistryServiceParams{
					DB: db,
					DockerClient: func(ctx context.Context) (registryInternal.RegistryDaemonClient, error) {
						return localDocker.GetClient(ctx)
					},
					Engine:          localDocker.Engine,
					KVService:       kvService,
					SettingsService: settingsService,
				})
			},
			provideUpdaterService,
			provideAuthMiddleware,
		),
		fx.Provide(
			eventInternal.New,
			gitrepoInternal.New,
			jobInternal.New,
			imageInternal.New,
			containerInternal.New,
			systemInternal.New,
			volumeInternal.New,
			updaterInternal.New,
			vulnerabilityInternal.New,
			provideProjectModule,
			gitopsInternal.New,
			variableInternal.New,
			uploadInternal.New,
			healthInternal.New,
			metricsInternal.New,
			roleInternal.New,
			groupInternal.New,
			apikeyInternal.New,
			templateInternal.New,
			environmentInternal.New,
			notificationInternal.New,
			authInternal.New,
			func(service *userInternal.UserService, tokens *authInternal.TokenCache, settingsService *settingsInternal.SettingsService) *userInternal.Module {
				return userInternal.New(service, tokens.InvalidateUser, settingsService)
			},
			func(service *activityInternal.ActivityService, localEnvironment *environmentInternal.EnvironmentService) *activityInternal.Module {
				return activityInternal.New(service, activityInternal.EnvironmentDependencies{
					ResolveEnvironmentName: localEnvironment.ResolveEnvironmentName,
				})
			},
			func(service *imageupdateInternal.ImageUpdateService, imageService *imageInternal.ImageService) *imageupdateInternal.Module {
				return imageupdateInternal.New(service, imageService.GetUpdateInfoByImageRefs)
			},
			func(
				service *settingsInternal.SettingsService,
				search *settingsInternal.SettingsSearchService,
				cfg *config.Config,
			) *settingsInternal.Module {
				return settingsInternal.New(settingsInternal.ModuleParams{
					Service: service,
					Search:  search,
					Config:  cfg,
				})
			},
			func(service *s3Internal.S3DestinationService) *s3Internal.Module {
				return s3Internal.New(service, nil)
			},
			func(service *registryInternal.ContainerRegistryService) *registryInternal.Module {
				return registryInternal.New(service, nil)
			},
		),
	)

	JobOptions = fx.Options(
		fx.Provide(
			fx.Annotate(scheduler.NewAutoUpdateJob, fx.ResultTags(`name:"auto-update"`)),
			scheduler.NewImageUpdateWatcher,
			scheduler.NewDockerClientRefreshJob,
			scheduler.NewEventCleanupJob,
			scheduler.NewMetricsSamplerWatcher,
			scheduler.NewPruningVolumeHelperJob,
			scheduler.NewScheduledPruneJob,
			provideFilesystemWatcherJob,
			fx.Annotate(scheduler.NewVulnerabilityScanJob, fx.ResultTags(`name:"vulnerability-scan"`)),
			scheduler.NewVulnerabilityRiskJob,
			fx.Annotate(provideAutoPatchJob, fx.ResultTags(`name:"auto-patch"`)),
			scheduler.NewAutoHealJob,
			scheduler.NewActivitySweepJob,
			scheduler.NewUploadSessionsCleanupJob,
			scheduler.NewGitCloneCleanupJob,
			scheduler.NewBackupRepositoryPruneJob,
			scheduler.NewProjectBackupDiscoveryJob,
			scheduler.NewExpiredSessionsCleanupJob,
		),
	)
)
