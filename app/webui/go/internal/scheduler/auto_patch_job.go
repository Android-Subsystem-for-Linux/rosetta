package scheduler

import (
	"context"

	dockerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/docker"
	imageInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/image"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/flow"
	scheduleutil "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/schedule"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

const (
	AutoPatchJobName     = "auto-patch"
	autoPatchDefaultCron = "0 3 * * *"
)

func NewAutoPatchJob(engine *flow.Engine, imageService *imageInternal.ImageService, settingsService *settingsInternal.SettingsService, dockerService *dockerInternal.DockerClientService) *flow.Job {
	return &flow.Job{
		Engine:   engine,
		Workflow: imageService.PatchWorkflow(),
		JobName:  AutoPatchJobName,
		ScheduleFn: func(ctx context.Context) string {
			return scheduleutil.Or(ctx, settingsService.GetStringSetting(ctx, "imageAutoPatchInterval"), autoPatchDefaultCron, AutoPatchJobName)
		},
		ShouldRunFn: func(ctx context.Context) bool {
			return dockerService.LocalDockerEnabled() && settingsService.IsFeatureEnabled(ctx, types.FeatureVulnerabilityManagement) && settingsService.GetBoolSetting(ctx, "imageAutoPatchEnabled")
		},
	}
}
