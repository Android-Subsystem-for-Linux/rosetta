package scheduler

import (
	"context"
	"log/slog"

	projectInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/project"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	ProjectBackupDiscoveryJob struct {
		projects *projectInternal.Module
	}
)

const (
	ProjectBackupDiscoveryJobName = "project-backup-discovery"
)

func NewProjectBackupDiscoveryJob(projects *projectInternal.Module) *ProjectBackupDiscoveryJob {
	return &ProjectBackupDiscoveryJob{projects: projects}
}

func (j *ProjectBackupDiscoveryJob) Name() string {
	return ProjectBackupDiscoveryJobName
}

func (j *ProjectBackupDiscoveryJob) Schedule(_ context.Context) string {
	return "45 * * * *"
}

func (j *ProjectBackupDiscoveryJob) Run(ctx context.Context) (types.SchedulerOutcome, error) {
	if err := j.projects.DiscoverBackupsAfterRestore(ctx); err != nil {
		slog.WarnContext(ctx, "Project backup discovery after a system restore failed", "jobName", ProjectBackupDiscoveryJobName, "error", err)
		return types.SchedulerOutcome{}, err
	}
	return types.SchedulerOutcome{Status: types.RunStatusSucceeded}, nil
}
