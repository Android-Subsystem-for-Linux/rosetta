// Package bootstrap wires dependency injection, HTTP/gRPC servers, logging, and background jobs for WebUI.
package bootstrap

import (
	"cmp"
	"context"
	"log/slog"
	"strings"
	"time"

	"go.uber.org/fx"

	mobyClient "github.com/moby/moby/client"

	"kit.getarcane.app/concurrency"

	activityInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/activity"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	containerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/container"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	dockerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/docker"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	eventInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/event"
	gitopsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/gitops"
	imageInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/image"
	kvInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/kv"
	notificationInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/notification"
	projectInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/project"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	variableInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/variable"
	volumeInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/volume"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/projects"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/startup"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type initializeStartupStateParams struct {
	fx.In

	AppCtx context.Context
	Config *config.Config
	DB     *database.DB

	Settings    *settingsInternal.SettingsService
	Environment *environmentInternal.EnvironmentService
	Activity    *activityInternal.ActivityService
	Event       *eventInternal.EventService
	GitOpsSync  *gitopsInternal.GitOpsSyncService
	Project     *projectInternal.ProjectService
	Container   *containerInternal.ContainerService
	Image       *imageInternal.ImageService
	KV          *kvInternal.KVService
	Docker      *dockerInternal.DockerClientService
}

const startupTaskTimeout = 30 * time.Second

func RegisterVariableHooks(lc fx.Lifecycle, appCtx context.Context, variables *variableInternal.VariableService) {
	projects.SetRuntimeGlobalEnv(nil, []string{"startup sync in progress"})
	lc.Append(fx.Hook{OnStart: func(context.Context) error {
		go variables.SyncAll(appCtx)
		return nil
	}})
}

func RegisterDockerHooks(
	lc fx.Lifecycle,
	appCtx context.Context,
	dockerService *dockerInternal.DockerClientService,
	projectService *projectInternal.ProjectService,
	volumeService *volumeInternal.VolumeService,
) {
	if !dockerService.LocalDockerEnabled() {
		return
	}
	var stopWatch func(context.Context) error
	lc.Append(fx.Hook{
		OnStart: func(context.Context) error {
			go func() {
				dockerCtx, cancelDocker := context.WithTimeout(appCtx, startupTaskTimeout)
				defer cancelDocker()
				startup.CleanupOrphanedVolumeHelpers(dockerCtx, volumeService.CleanupOrphanedVolumeHelpers)
				startup.TestDockerConnection(dockerCtx, func(ctx context.Context) error {
					_, err := dockerService.Call(ctx, dockerInternal.TimeoutDockerAPI, func(ctx context.Context, dockerClient *mobyClient.Client) (struct{}, error) {
						version, err := dockerClient.ServerVersion(ctx, mobyClient.ServerVersionOptions{})
						if err != nil {
							return struct{}{}, err
						}
						effectiveAPIVersion := cmp.Or(strings.TrimSpace(dockerClient.ClientVersion()), strings.TrimSpace(version.APIVersion))
						slog.InfoContext(ctx, "Docker API versions detected", "clientApiVersion", dockerClient.ClientVersion(), "serverApiVersion", version.APIVersion, "effectiveApiVersion", effectiveAPIVersion)
						return struct{}{}, nil
					})
					return err
				})
			}()
			stopWatch = concurrency.Supervise(appCtx, concurrency.SuperviseConfig{
				Run:  projectService.WatchStatuses,
				Name: "project status watcher",
			}).Stop
			return nil
		},
		OnStop: func(stopCtx context.Context) error {
			if stopWatch == nil {
				return nil
			}
			return stopWatch(stopCtx)
		},
	})
}

func RegisterNotificationHooks(
	lc fx.Lifecycle,
	appCtx context.Context,
	notificationService *notificationInternal.NotificationService,
	dockerService *dockerInternal.DockerClientService,
	projectService *projectInternal.ProjectService,
) {
	projectService.Deployments.Subscribe(func(report types.NotificationDispatchDeployment) {
		go notificationService.SendDeploymentNotification(appCtx, report)
	})
	if !dockerService.LocalDockerEnabled() {
		return
	}
	var stop func(context.Context) error
	lc.Append(fx.Hook{
		OnStart: func(context.Context) error {
			stop = concurrency.Supervise(appCtx, concurrency.SuperviseConfig{
				Run: func(ctx context.Context) error {
					return notificationService.WatchContainerEvents(ctx, dockerService.EventBus())
				},
				Name: "container event notifier",
			}).Stop
			return nil
		},
		OnStop: func(stopCtx context.Context) error {
			if stop == nil {
				return nil
			}
			return stop(stopCtx)
		},
	})
}

func InitializeStartupState(p initializeStartupStateParams) error {
	p.Activity.Changes.Subscribe(func(environmentID string) {
		p.Event.PublishChange(environmentID, "activity")
	})

	for _, task := range []struct {
		run  func(context.Context) error
		name string
	}{
		{name: "normalize projects directory", run: p.Settings.NormalizeProjectsDirectory},
		{name: "normalize builds directory", run: p.Settings.NormalizeBuildsDirectory},
		{name: "encrypt stored sensitive settings", run: p.Settings.EncryptStoredSensitiveSettings},
		{name: "ensure local environment", run: func(ctx context.Context) error {
			return p.Environment.EnsureLocalEnvironment(ctx, p.Config.GetAppURL())
		}},
		{name: "clean up orphaned GitOps syncs", run: p.GitOpsSync.CleanupOrphanedSyncsOnStartup},
		{name: "clean up leaked GitOps scratch directories", run: p.GitOpsSync.CleanupLeakedScratchDirsOnStartup},
		{name: "clean up leaked git clone directories", run: p.GitOpsSync.CleanupLeakedCloneDirsOnStartup},
		{name: "reconcile directory GitOps projects", run: p.GitOpsSync.ReconcileDirectorySyncProjectsOnStartup},
		{name: "recover interrupted project renames", run: p.Project.RecoverProjectRenameJournals},
		{name: "recover interrupted container redeploys", run: p.Container.RecoverInterruptedRedeploys},
		{name: "recover stuck project statuses", run: p.Project.RecoverStuckProjectStatuses},
		{name: "remove interrupted project restore directories", run: p.Project.RemoveRestoreScratchDirectories},
		{name: "fail interrupted image patches", run: p.Image.RecoverInterruptedPatches},
	} {
		taskCtx, cancelTask := context.WithTimeout(p.AppCtx, startupTaskTimeout)
		if err := task.run(taskCtx); err != nil {
			slog.WarnContext(p.AppCtx, "Startup task failed", "task", task.name, "error", err)
		}
		cancelTask()
	}

	startup.CleanupUnknownSettings(p.AppCtx, p.Settings)
	return nil
}
