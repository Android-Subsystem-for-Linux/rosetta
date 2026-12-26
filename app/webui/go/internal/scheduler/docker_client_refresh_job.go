package scheduler

import (
	"context"
	"log/slog"

	dockerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/docker"
	scheduleutil "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/schedule"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	DockerClientRefreshJob struct {
		dockerClientService *dockerInternal.DockerClientService
		settingsService     *settingsInternal.SettingsService
	}
)

const (
	DockerClientRefreshJobName         = "docker-client-refresh"
	dockerClientRefreshDefaultSchedule = "*/5 * * * *"
)

func NewDockerClientRefreshJob(dockerClientService *dockerInternal.DockerClientService, settingsService *settingsInternal.SettingsService) *DockerClientRefreshJob {
	return &DockerClientRefreshJob{
		dockerClientService: dockerClientService,
		settingsService:     settingsService,
	}
}

func (j *DockerClientRefreshJob) Name() string {
	return DockerClientRefreshJobName
}

func (j *DockerClientRefreshJob) ShouldSchedule(context.Context) bool {
	return j.dockerClientService.LocalDockerEnabled()
}

func (j *DockerClientRefreshJob) Schedule(ctx context.Context) string {
	return scheduleutil.Or(ctx, j.settingsService.GetStringSetting(ctx, "dockerClientRefreshInterval"), dockerClientRefreshDefaultSchedule, "docker-client-refresh")
}

func (j *DockerClientRefreshJob) Run(ctx context.Context) (types.SchedulerOutcome, error) {
	if err := j.dockerClientService.RefreshClient(ctx); err != nil {
		slog.WarnContext(ctx, "Docker client refresh failed", "error", err)
		return types.SchedulerOutcome{}, err
	}

	slog.DebugContext(ctx, "Docker client refresh completed")
	return types.SchedulerOutcome{Status: types.RunStatusSucceeded}, nil
}
