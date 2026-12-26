package di

import (
	"context"
	"encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/go-openapi/testify/v2/require"
	"github.com/libtnb/sqlite"
	"go.uber.org/fx"
	"go.uber.org/fx/fxtest"
	"gorm.io/gorm"

	mobyEvents "github.com/moby/moby/api/types/events"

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
	imageInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/image"
	imageupdateInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/imageupdate"
	jobInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/job"
	kvInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/kv"
	networkInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/network"
	notificationInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/notification"
	portInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/port"
	projectInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/project"
	registryInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/registry"
	roleInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/role"
	s3Internal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/s3"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/flow"
	sessionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/session"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	systemInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/system"
	templateInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/template"
	updaterInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/updater"
	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	variableInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/variable"
	versionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/version"
	volumeInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/volume"
	vulnerabilityInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/vulnerability"
	webhookInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/webhook"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/agent"
)

type (
	graphParams struct {
		fx.In

		AppImages         *appimagesInternal.ApplicationImagesService
		User              *userInternal.UserService
		Project           *projectInternal.ProjectService
		Environment       *environmentInternal.EnvironmentService
		Settings          *settingsInternal.SettingsService
		KV                *kvInternal.KVService
		JobSchedule       *jobInternal.JobService
		Container         *containerInternal.Module
		Image             *imageInternal.ImageService
		Build             *buildInternal.BuildService
		Lifecycle         *projectInternal.LifecycleService
		Volume            *volumeInternal.Module
		BackupEngine      *backupInternal.Engine
		S3Destination     *s3Internal.Module
		Network           *networkInternal.NetworkService
		Port              *portInternal.PortService
		ImageUpdate       *imageupdateInternal.ImageUpdateService
		Session           *sessionInternal.SessionService
		Auth              *authInternal.AuthService
		Docker            *dockerInternal.DockerClientService
		Template          *templateInternal.TemplateService
		ContainerRegistry *registryInternal.ContainerRegistryService
		System            *systemInternal.Module
		Diagnostics       *diagnosticsInternal.DiagnosticsService
		Updater           *updaterInternal.Module
		Event             *eventInternal.EventService
		Activity          *activityInternal.ActivityService
		Version           *versionInternal.VersionService
		Notification      *notificationInternal.NotificationService
		ApiKey            *apikeyInternal.ApiKeyService
		GitRepository     *gitrepoInternal.GitRepositoryService
		GitOpsSync        *gitopsInternal.GitOpsSyncService
		Webhook           *webhookInternal.Module
		Vulnerability     *vulnerabilityInternal.VulnerabilityService
		Role              *roleInternal.RoleService
		Variable          *variableInternal.VariableService
		AuthMiddleware    *authInternal.AuthMiddleware

		AutoUpdate             *flow.Job `name:"auto-update"`
		ImageUpdateWatcher     *scheduler.ImageUpdateWatcher
		DockerClientRefresh    *scheduler.DockerClientRefreshJob
		EventCleanup           *scheduler.EventCleanupJob
		PruningVolumeHelper    *scheduler.PruningVolumeHelperJob
		ExpiredSessionsCleanup *scheduler.ExpiredSessionsCleanupJob
		ScheduledPrune         *scheduler.ScheduledPruneJob
		FilesystemWatcher      *scheduler.FilesystemWatcherJob
		VulnerabilityScan      *flow.Job `name:"vulnerability-scan"`
		AutoHeal               *scheduler.AutoHealJob
	}
)

func TestOptionsValidate(t *testing.T) {
	_, cancel := context.WithCancelCause(t.Context())
	defer cancel(nil)
	err := fx.ValidateApp(
		fx.Supply(
			cancel,
			&config.Config{},
			settingsInternal.Env{},
			(*database.DB)(nil),
			&http.Client{},
			&agent.MTLS{},
			fx.Annotated{Name: "encryptionKey", Target: "test-encryption-key"},
		),
		fx.Provide(func() context.Context { return t.Context() }),
		ActorOptions,
		ServiceOptions,
		JobOptions,
		fx.Invoke(func(graphParams) {}),
	)
	require.NoError(t, err)
}

func TestDockerEventLifecycle(t *testing.T) {
	for _, mode := range []string{"manager", "agent"} {
		t.Run(mode, func(t *testing.T) {
			streamStopped := make(chan struct{})
			var stopped sync.Once
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if strings.HasSuffix(r.URL.Path, "/_ping") {
					w.Header().Set("Api-Version", "1.56")
					return
				}
				if !strings.HasSuffix(r.URL.Path, "/events") {
					http.NotFound(w, r)
					return
				}
				w.Header().Set("Content-Type", "application/json")
				err := json.MarshalWrite(
					w,
					mobyEvents.Message{
						Type:   mobyEvents.ContainerEventType,
						Action: mobyEvents.ActionStart,
						Actor: mobyEvents.Actor{
							ID:         "daemon-container",
							Attributes: map[string]string{"name": "external"},
						},
					},
				)
				if err != nil {
					return
				}
				w.(http.Flusher).Flush()
				<-r.Context().Done()
				stopped.Do(func() { close(streamStopped) })
			}))
			t.Cleanup(server.Close)
			db, err := gorm.Open(sqlite.Open(":memory:"), &gorm.Config{})
			require.NoError(t, err)
			sqlDB, err := db.DB()
			require.NoError(t, err)
			sqlDB.SetMaxOpenConns(1)
			t.Cleanup(func() { require.NoError(t, sqlDB.Close()) })
			require.NoError(t, db.AutoMigrate(&eventInternal.Event{}, &settingsInternal.SettingVariable{}))
			databaseDB := &database.DB{DB: db}
			cfg := &config.Config{AgentEnabled: mode == "agent"}
			settingsService, err := settingsInternal.NewSettingsService(settingsInternal.SettingsServiceParams{
				Ctx:    t.Context(),
				DB:     databaseDB,
				Config: cfg,
				Env:    settingsInternal.Env{"dockerHost": server.URL},
			})
			require.NoError(t, err)
			lifecycle := fxtest.NewLifecycle(t)
			eventService := eventInternal.NewEventService(databaseDB, cfg, nil)
			provideDockerClientService(dockerClientServiceParams{
				Ctx:           t.Context(),
				Lifecycle:     lifecycle,
				DB:            databaseDB,
				LocalSettings: settingsService,
				EventService:  eventService,
				Config:        &config.Config{LocalDockerEnabled: true},
			})
			t.Cleanup(func() {
				ctx, cancel := context.WithTimeout(context.WithoutCancel(t.Context()), 3*time.Second)
				defer cancel()
				require.NoError(t, lifecycle.Stop(ctx))
			})
			require.NoError(t, lifecycle.Start(t.Context()))
			require.Eventually(t, func() bool {
				var count int64
				return db.Model(&eventInternal.Event{}).Count(&count).Error == nil && count == 1
			}, 2*time.Second, 10*time.Millisecond)
			var record eventInternal.Event
			require.NoError(t, db.First(&record).Error)
			require.Equal(t, eventInternal.EventTypeContainerStart, record.Type)
			require.Equal(t, "System", *record.Username)
			require.Equal(t, "0", *record.EnvironmentID)
			require.Equal(t, "docker", record.Metadata["source"])
			stopCtx, cancel := context.WithTimeout(t.Context(), 3*time.Second)
			defer cancel()
			require.NoError(t, lifecycle.Stop(stopCtx))
			select {
			case <-streamStopped:
			case <-stopCtx.Done():
				t.Fatal("Docker event stream was not joined")
			}
		})
	}
}
