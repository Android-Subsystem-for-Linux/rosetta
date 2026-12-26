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
	enrollmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/enrollment"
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
	webhookInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/webhook"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/activity"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/agent"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/resources"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

var (
	ActorOptions = fx.Options(
		fx.Provide(provideActorRuntime, provideRunCoordinator),
		fx.Provide(provideAdmissionGate),
		fx.Provide(fx.Annotate(provideJobScheduler, fx.As(fx.Self()), fx.As(new(types.DynamicScheduler)), fx.As(new(types.JobController)))),
		fx.Provide(provideWorkflowEngine),
		fx.Provide(provideTunnelRegistry),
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
			fx.Annotate(environmentInternal.NewRemoteTransport, fx.As(fx.Self()), fx.As(new(environmentInternal.RemoteProxy))),
			func(users *userInternal.UserService, roles *roleInternal.RoleService, tokens *authInternal.TokenCache) environmentInternal.UserInvalidator {
				return func(userID string) {
					users.InvalidateUser(userID)
					roles.InvalidateUser(userID)
					tokens.InvalidateUser(userID)
				}
			},
			fx.Annotate(environmentInternal.NewEnvironmentService,
				fx.OnStart(func(ctx context.Context, service *environmentInternal.EnvironmentService) error {
					return service.LoadAccessTokens(ctx)
				}),
			),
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
			fx.Annotate(variableInternal.NewVariableService, fx.As(fx.Self()), fx.As(new(environmentInternal.VariableSyncer))),
			backupInternal.NewRecoveryKeyStore,
			backupInternal.NewPolicies,
			uploadInternal.NewUploadService,
			healthInternal.NewService,
			fx.Annotate(authInternal.NewTokenCache, fx.OnStop((*authInternal.TokenCache).Stop)),
			authInternal.NewAuthService,
			settingsInternal.NewSettingsSearchService,
			fx.Annotate(settingsInternal.NewSettingsService, fx.OnStop(func(ctx context.Context, service *settingsInternal.SettingsService) error { return service.Stop(ctx) })),
			provideVolumeService,
			provideWithWorkflows(webhookInternal.NewWebhookService),
			groupInternal.NewGroupService,
			appimagesInternal.NewApplicationImagesService,
			enrollmentInternal.NewEnrollmentService,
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
			func(db *database.DB, localEnvironment *environmentInternal.EnvironmentService) *s3Internal.S3DestinationService {
				return s3Internal.NewS3DestinationService(s3Internal.S3DestinationServiceParams{
					DB:                     db,
					CheckRemoteReferences:  localEnvironment.CheckS3DestinationReferences,
					ForgetRemoteReferences: localEnvironment.ForgetS3DestinationReferences,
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
			enrollmentInternal.New,
			webhookInternal.New,
			notificationInternal.New,
			authInternal.New,
			func(service *userInternal.UserService, tokens *authInternal.TokenCache, settingsService *settingsInternal.SettingsService) *userInternal.Module {
				return userInternal.New(service, tokens.InvalidateUser, settingsService)
			},
			func(service *activityInternal.ActivityService, localEnvironment *environmentInternal.EnvironmentService, eventService *eventInternal.EventService) *activityInternal.Module {
				return activityInternal.New(service, activityInternal.EnvironmentDependencies{
					ProxyJSONRequest:               localEnvironment.ProxyJSONRequest,
					ListActiveRemoteEnvironments:   localEnvironment.ListActiveRemoteEnvironments,
					GetActiveRemoteEnvironment:     localEnvironment.GetActiveRemoteEnvironmentSnapshot,
					ProxyJSONRequestForEnvironment: localEnvironment.ProxyJSONRequestForEnvironment,
					ResolveEnvironmentName:         localEnvironment.ResolveEnvironmentName,
					Changes:                        eventService.Changes,
					EnvironmentChanges:             eventService.EnvironmentChanges,
				})
			},
			func(service *imageupdateInternal.ImageUpdateService, imageService *imageInternal.ImageService) *imageupdateInternal.Module {
				return imageupdateInternal.New(service, imageService.GetUpdateInfoByImageRefs)
			},
			func(
				service *settingsInternal.SettingsService,
				search *settingsInternal.SettingsSearchService,
				localEnvironment *environmentInternal.EnvironmentService,
				cfg *config.Config,
				mtls *agent.MTLS,
			) *settingsInternal.Module {
				return settingsInternal.New(settingsInternal.ModuleParams{
					Service:         service,
					Search:          search,
					ProxyRemoteJSON: localEnvironment.ProxyJSONRequest,
					Config:          cfg,
					MTLS:            mtls,
				})
			},
			func(service *s3Internal.S3DestinationService, localEnvironment *environmentInternal.EnvironmentService) *s3Internal.Module {
				return s3Internal.New(service, func(ctx context.Context) {
					localEnvironment.QueueRemoteSync(ctx, "S3 destinations", localEnvironment.SyncS3DestinationsToEnvironment)
				})
			},
			func(service *registryInternal.ContainerRegistryService, localEnvironment *environmentInternal.EnvironmentService) *registryInternal.Module {
				return registryInternal.New(service, func(ctx context.Context) {
					localEnvironment.QueueRemoteSync(ctx, "registries", localEnvironment.SyncRegistriesToEnvironment)
				})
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
