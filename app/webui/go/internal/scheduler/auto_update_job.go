package scheduler

import (
	"context"

	dockerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/docker"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/flow"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/schedule"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	updaterInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/updater"
)

const (
	autoUpdateDefaultSchedule = "0 0 * * *"
)

// Interrupted runs that cannot resume fall back to frozen-plan recovery.
func NewAutoUpdateJob(
	engine *flow.Engine,
	updaterService *updaterInternal.UpdaterService,
	settingsService *settingsInternal.SettingsService,
	dockerService *dockerInternal.DockerClientService,
) *flow.Job {
	return &flow.Job{
		Engine:   engine,
		Workflow: updaterService.AutoUpdateWorkflow(),
		JobName:  "auto-update",
		ScheduleFn: func(ctx context.Context) string {
			return schedule.Or(ctx, settingsService.GetStringSetting(ctx, "autoUpdateInterval"), autoUpdateDefaultSchedule, "auto-update")
		},
		ShouldRunFn: func(ctx context.Context) bool {
			return dockerService.LocalDockerEnabled() && settingsService.GetBoolSetting(ctx, "autoUpdate") && settingsService.GetBoolSetting(ctx, "pollingEnabled")
		},
		FallbackFn:      updaterService.ReconcilePending,
		ValidateRetryFn: updaterService.ValidateAutoUpdateRetry,
	}
}
