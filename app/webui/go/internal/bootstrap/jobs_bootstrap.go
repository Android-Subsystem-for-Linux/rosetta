package bootstrap

import (
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"log/slog"
	"slices"
	"time"

	"go.uber.org/fx"

	activityInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/activity"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	gitopsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/gitops"
	jobInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/job"
	projectInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/project"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/flow"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/runs"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	systemInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/system"
	volumeInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/volume"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	RegisterJobsParams struct {
		fx.In

		Lifecycle fx.Lifecycle
		AppCtx    context.Context
		Config    *config.Config
		Scheduler types.JobScheduler

		Activity    *activityInternal.ActivityService
		Environment *environmentInternal.EnvironmentService
		JobSchedule *jobInternal.JobService
		Settings    *settingsInternal.SettingsService
		Volume      *volumeInternal.VolumeService
		System      *systemInternal.SystemService
		Projects    *projectInternal.Module

		AutoUpdate             *flow.Job `name:"auto-update"`
		ImageUpdateWatcher     *scheduler.ImageUpdateWatcher
		DockerClientRefresh    *scheduler.DockerClientRefreshJob
		EventCleanup           *scheduler.EventCleanupJob
		PruningVolumeHelper    *scheduler.PruningVolumeHelperJob
		ScheduledPrune         *scheduler.ScheduledPruneJob
		FilesystemWatcher      *scheduler.FilesystemWatcherJob
		VulnerabilityScan      *flow.Job `name:"vulnerability-scan"`
		VulnerabilityRisk      *scheduler.VulnerabilityRiskJob
		AutoPatch              *flow.Job `name:"auto-patch"`
		AutoHeal               *scheduler.AutoHealJob
		ActivitySweep          *scheduler.ActivitySweepJob
		UploadSessionsCleanup  *scheduler.UploadSessionsCleanupJob
		GitCloneCleanup        *scheduler.GitCloneCleanupJob
		BackupRepositoryPrune  *scheduler.BackupRepositoryPruneJob
		ProjectDiscovery       *scheduler.ProjectBackupDiscoveryJob
		ExpiredSessionsCleanup *scheduler.ExpiredSessionsCleanupJob
	}

	dynamicJobsParams struct {
		AppCtx      context.Context
		Config      *config.Config
		Environment *environmentInternal.EnvironmentService
		JobSchedule *jobInternal.JobService
		Volume      *volumeInternal.VolumeService
		System      *systemInternal.SystemService
		Projects    *projectInternal.Module
	}

	StartJobSchedulerParams struct {
		fx.In

		Lifecycle          fx.Lifecycle
		AppCtx             context.Context
		Config             *config.Config
		Scheduler          types.JobScheduler
		Coordinator        *runs.Coordinator
		Workflows          *flow.Engine
		ImageUpdateWatcher *scheduler.ImageUpdateWatcher
		MetricsSampler     *scheduler.MetricsSamplerWatcher
		JobSchedule        *jobInternal.JobService
		Settings           *settingsInternal.SettingsService
		Volume             *volumeInternal.VolumeService
		System             *systemInternal.SystemService
		GitOpsSync         *gitopsInternal.GitOpsSyncService
		Projects           *projectInternal.Module
	}

	settingsSubscriptionsParams struct {
		Lifecycle    fx.Lifecycle
		LifecycleCtx context.Context
		Config       *config.Config
		Scheduler    settingsEffectsScheduler
		Settings     settingsChangeSubscriber
		JobSchedule  *jobInternal.JobService

		AutoUpdate         *flow.Job
		ImageUpdateWatcher *scheduler.ImageUpdateWatcher
		FilesystemWatcher  *scheduler.FilesystemWatcherJob
		ScheduledPrune     *scheduler.ScheduledPruneJob
		VulnerabilityScan  *flow.Job
		VulnerabilityRisk  *scheduler.VulnerabilityRiskJob
		AutoPatch          *flow.Job
		AutoHeal           *scheduler.AutoHealJob
	}

	settingsChangeSubscriber interface {
		SubscribeSettingsChanges(keys []string, callback func([]types.SettingUpdate)) func()
	}

	settingsEffectsScheduler interface {
		AddJob(ctx context.Context, job types.SchedulerJob) error
	}
)

func StartJobScheduler(p StartJobSchedulerParams) {
	schedulerCtx, cancelScheduler := context.WithCancel(p.AppCtx)
	p.Lifecycle.Append(fx.Hook{
		OnStart: func(ctx context.Context) error {
			started := false
			defer func() {
				if !started {
					cancelScheduler()
				}
			}()
			slog.InfoContext(p.AppCtx, "Starting scheduler", "timezone", p.Config.TimezoneName(), "utcOffset", time.Now().In(p.Config.GetLocation()).Format("-07:00"))
			standalone, workflowStartErr := p.Workflows.StartAndStandalone(ctx)
			if workflowStartErr != nil {
				return fmt.Errorf("start workflow monitors: %w", workflowStartErr)
			}
			if startErr := p.Coordinator.Start(ctx, schedulerCtx); startErr != nil {
				return fmt.Errorf("initialize scheduler: %w", startErr)
			}
			if reconcileErr := reconcileCoordinatorStartup(ctx, p, standalone); reconcileErr != nil {
				return fmt.Errorf("reconcile scheduler startup: %w", reconcileErr)
			}
			p.GitOpsSync.RegisterAutoSyncJobsOnStartup(ctx)
			p.GitOpsSync.SubscribeProjectFileChanges()
			if p.Config.LocalDockerEnabled {
				if err := p.Scheduler.RegisterBusWatcher(p.ImageUpdateWatcher, true); err != nil {
					return err
				}
				if err := p.Scheduler.RegisterBusWatcher(p.MetricsSampler, false); err != nil {
					return err
				}
			}
			if startSchedulerErr := p.Scheduler.StartScheduler(ctx); startSchedulerErr != nil {
				return fmt.Errorf("start scheduler: %w", startSchedulerErr)
			}
			p.Coordinator.Activate()
			if p.Config.LocalDockerEnabled {
				if _, submitErr := p.Coordinator.Submit(ctx, types.SchedulerRequest{JobID: scheduler.ProjectBackupDiscoveryJobName, EnvironmentID: "0", Trigger: "startup"}); submitErr != nil {
					slog.WarnContext(ctx, "Failed to submit startup job", "job", scheduler.ProjectBackupDiscoveryJobName, "error", submitErr)
				}
			}
			p.Workflows.Ready()
			if ctx.Err() != nil {
				return fmt.Errorf("complete scheduler startup: %w", ctx.Err())
			}
			started = true
			return nil
		},
		OnStop: func(ctx context.Context) error {
			cancelScheduler()
			if stopErr := errors.Join(p.Coordinator.Stop(ctx), p.Scheduler.Stop(ctx)); stopErr != nil {
				slog.ErrorContext(ctx, "Job scheduler exited with error", "error", stopErr)
				return stopErr
			}
			slog.InfoContext(ctx, "Scheduler stopped")
			return nil
		},
	})
}

func reconcileCoordinatorStartup(ctx context.Context, p StartJobSchedulerParams, standalone []types.SchedulerRun) error {
	records, err := p.Coordinator.Records(ctx)
	if err != nil {
		return err
	}
	activities, backups := []string{}, []string{}
	for _, record := range append(records, types.SchedulerQueueRecord{Runs: standalone}) {
		for _, run := range record.Runs {
			if run.Status.Terminal() {
				continue
			}
			for _, target := range run.Outcome.Targets {
				var checkpoint struct {
					BackupID string `json:"backupId"`
				}
				if len(target.RecoveryData) == 0 {
					continue
				}
				if decodeErr := json.Unmarshal(target.RecoveryData, &checkpoint); decodeErr != nil {
					return fmt.Errorf("decode startup recovery evidence: %w", decodeErr)
				}
				if checkpoint.BackupID != "" {
					backups = append(backups, checkpoint.BackupID)
				}
			}
		}
	}
	for _, run := range standalone {
		if run.ActivityID != "" {
			activities = append(activities, run.ActivityID)
		}
	}
	if err := p.Volume.ReconcileInterruptedBackups(ctx, backups...); err != nil {
		return err
	}
	if err := p.System.ReconcileInterruptedBackups(ctx, backups...); err != nil {
		return err
	}
	if err := p.GitOpsSync.ReconcileInterruptedBackupsOnStartup(ctx, backups...); err != nil {
		return err
	}
	if err := p.Projects.ReconcileInterruptedBackups(ctx, backups...); err != nil {
		return err
	}
	return p.JobSchedule.ReconcileStartupActivities(ctx, activities...)
}

func RegisterJobs(params RegisterJobsParams) error {
	jobs := []types.SchedulerJob{
		params.AutoUpdate,
		params.DockerClientRefresh,
		params.EventCleanup,
		params.ScheduledPrune,
		params.VulnerabilityScan,
		params.VulnerabilityRisk,
		params.AutoPatch,
		params.AutoHeal,
		params.ActivitySweep,
		params.UploadSessionsCleanup,
		params.GitCloneCleanup,
		params.ExpiredSessionsCleanup,
	}
	if params.Config.LocalDockerEnabled {
		jobs = append(jobs, params.PruningVolumeHelper, params.BackupRepositoryPrune, params.ProjectDiscovery)
	}
	for _, job := range jobs {
		if err := params.Scheduler.RegisterJob(job); err != nil {
			return err
		}
	}

	registerDynamicJobs(dynamicJobsParams{
		AppCtx:      params.AppCtx,
		Config:      params.Config,
		Environment: params.Environment,
		JobSchedule: params.JobSchedule,
		Volume:      params.Volume,
		System:      params.System,
		Projects:    params.Projects,
	})

	return setupSettingsSubscriptions(settingsSubscriptionsParams{
		Lifecycle:          params.Lifecycle,
		LifecycleCtx:       params.AppCtx,
		Config:             params.Config,
		Scheduler:          params.Scheduler,
		Settings:           params.Settings,
		JobSchedule:        params.JobSchedule,
		AutoUpdate:         params.AutoUpdate,
		ImageUpdateWatcher: params.ImageUpdateWatcher,
		FilesystemWatcher:  params.FilesystemWatcher,
		ScheduledPrune:     params.ScheduledPrune,
		VulnerabilityScan:  params.VulnerabilityScan,
		VulnerabilityRisk:  params.VulnerabilityRisk,
		AutoPatch:          params.AutoPatch,
		AutoHeal:           params.AutoHeal,
	})
}

func rescheduleJob(ctx context.Context, jobScheduler settingsEffectsScheduler, schedulerJob types.SchedulerJob) func([]types.SettingUpdate) {
	return func(_ []types.SettingUpdate) {
		if err := jobScheduler.AddJob(ctx, schedulerJob); err != nil {
			slog.WarnContext(ctx, "Failed to reschedule job", "job", schedulerJob.Name(), "error", err)
		}
	}
}

func registerDynamicJobs(params dynamicJobsParams) {
	params.Volume.RegisterBackupJobsOnStartup(params.AppCtx)
	params.Projects.RegisterBackupJobsOnStartup(params.AppCtx)
	params.System.RegisterBackupJobOnStartup(params.AppCtx)

	params.JobSchedule.OnEnvironmentHealthReschedule = func(ctx context.Context) {
		params.Environment.RescheduleHealthJobs(ctx)
	}
	params.JobSchedule.RunEnvironmentHealthNow = func(ctx context.Context) error {
		return params.Environment.RunHealthChecksNow(ctx)
	}
	params.Environment.RescheduleHealthJobs(params.AppCtx)
}

func setupSettingsSubscriptions(params settingsSubscriptionsParams) error {
	unsubscribes := make([]func(), 0, 8)
	subscribe := func(keys []string, callback func([]types.SettingUpdate)) {
		unsubscribes = append(unsubscribes, params.Settings.SubscribeSettingsChanges(keys, callback))
	}
	rescheduleOn := func(keys []string, job types.SchedulerJob) {
		subscribe(keys, rescheduleJob(params.LifecycleCtx, params.Scheduler, job))
	}
	subscribe([]string{"pollingEnabled", "pollingInterval"}, func(_ []types.SettingUpdate) {
		params.ImageUpdateWatcher.RefreshSchedule()
		params.ImageUpdateWatcher.Trigger()
		if err := params.Scheduler.AddJob(params.LifecycleCtx, params.AutoUpdate); err != nil {
			slog.WarnContext(params.LifecycleCtx, "Failed to reschedule auto-update job", "error", err)
		}
	})
	rescheduleOn([]string{"autoUpdate", "autoUpdateInterval"}, params.AutoUpdate)
	subscribe([]string{"dockerClientRefreshInterval", "environmentHealthInterval", "eventCleanupInterval", "expiredSessionsCleanupInterval"}, func(updates []types.SettingUpdate) {
		changedKeys := make([]string, 0, len(updates))
		for _, update := range updates {
			changedKeys = append(changedKeys, update.Key)
		}
		if err := params.JobSchedule.RescheduleJobsForSettingKeys(params.LifecycleCtx, changedKeys); err != nil {
			slog.WarnContext(params.LifecycleCtx, "Failed to reschedule jobs after settings change", "keys", changedKeys, "error", err)
		}
	})
	subscribe([]string{"projectsDirectory", "projectsDirectories", "followProjectSymlinks", "projectScanMaxDepth"}, func(_ []types.SettingUpdate) {
		if err := params.FilesystemWatcher.RestartProjectsWatcher(params.LifecycleCtx); err != nil {
			slog.WarnContext(params.LifecycleCtx, "Failed to restart projects filesystem watcher", "error", err)
			params.FilesystemWatcher.RequestRestart()
		}
	})
	subscribe([]string{"templatesDirectory"}, func(_ []types.SettingUpdate) {
		if err := params.FilesystemWatcher.RestartTemplatesWatcher(params.LifecycleCtx); err != nil {
			slog.WarnContext(params.LifecycleCtx, "Failed to restart templates filesystem watcher", "error", err)
			params.FilesystemWatcher.RequestRestart()
		}
	})
	rescheduleOn([]string{"scheduledPruneEnabled", "scheduledPruneInterval"}, params.ScheduledPrune)
	rescheduleOn([]string{
		types.FeatureVulnerabilityManagementSettingKey, "vulnerabilityScanEnabled", "vulnerabilityScanInterval", "trivyNetwork", "trivySecurityOpts", "trivyPrivileged",
		"trivyResourceLimitsEnabled", "trivyCpuLimit", "trivyMemoryLimitMb", "trivyConcurrentScanContainers",
	}, params.VulnerabilityScan)
	rescheduleOn([]string{types.FeatureVulnerabilityManagementSettingKey}, params.VulnerabilityRisk)
	rescheduleOn([]string{types.FeatureVulnerabilityManagementSettingKey, "imageAutoPatchEnabled", "imageAutoPatchInterval"}, params.AutoPatch)
	rescheduleOn([]string{
		"autoHealEnabled", "autoHealInterval", "autoHealExcludedContainers", "autoHealMode", "autoHealMaxRestarts", "autoHealRestartWindow",
	}, params.AutoHeal)

	params.Lifecycle.Append(fx.Hook{
		OnStop: func(context.Context) error {
			for _, unsubscribe := range slices.Backward(unsubscribes) {
				unsubscribe()
			}
			return nil
		},
	})
	return nil
}
