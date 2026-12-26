package backup

import (
	"cmp"
	"context"
	"fmt"
	"log/slog"
	"slices"

	mobyContainer "github.com/moby/moby/api/types/container"
	mobyMount "github.com/moby/moby/api/types/mount"
	mobyClient "github.com/moby/moby/client"

	kit "kit.getarcane.app"
	"kit.getarcane.app/docker"

	backupInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/backup"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	eventInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/event"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/runs"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

const (
	backupMountMissingWarning = "No volume is mounted at /backups. Backups will only live inside Docker unless you configure a host path."

	systemRecoverySnapshotLabel = "webui-system-recovery"
)

func backupMountWarningFromArcaneMounts(mounts []mobyContainer.MountPoint) string {
	restoresMounted := slices.ContainsFunc(mounts, func(m mobyContainer.MountPoint) bool { return m.Destination == "/restores" })
	if docker.MountForDestination(mounts, "/backups", "/backups") != nil || restoresMounted {
		return ""
	}
	return backupMountMissingWarning
}

func (s *Service) backupMountWarning(_ context.Context) string {
	return ""
}

func backupArchiveFilename(backupID string) (string, error) {
	name, err := kit.ValidateFileName(backupID)
	if err != nil {
		return "", fmt.Errorf("invalid backup id: %w", err)
	}
	return name + ".tar.gz", nil
}

func (s *Service) snapshotRepository(ctx context.Context, dockerClient *mobyClient.Client, entry *types.VolumeBackup) (backupInternal.Repository, string, error) {
	if entry.LocalSnapshotID != "" {
		local, err := s.deps.Repository.Local(ctx, dockerClient, backupInternal.LocalRepositoryOptions{ReadOnly: true})
		return local, entry.LocalSnapshotID, err
	}
	if entry.RemoteSnapshotID != "" {
		remote, err := s.deps.Repository.Remote(ctx, entry.S3DestinationID, entry.RemoteInstanceID)
		return remote, entry.RemoteSnapshotID, err
	}
	return backupInternal.Repository{}, "", common.ErrVolumeBackupNoSnapshot
}

func (s *Service) acquireVolumeRun(ctx context.Context, volumeName string) (*runs.Lease, error) {
	lease, admitted, err := s.deps.Engine.TryAcquireRun(ctx, backupInternal.VolumeAdmissionScope, volumeName)
	if err != nil {
		return nil, err
	}
	if !admitted {
		return nil, s.deps.AlreadyRunning
	}
	return lease, nil
}

func (s *Service) logBackupEvent(ctx context.Context, eventType eventInternal.EventType, volumeName string, user *types.Actor, metadata database.JSON) {
	actor := cmp.Or(user, &types.SystemUser)
	if err := s.deps.Events.LogResourceEvent(ctx, eventInternal.ResourceEvent{
		Type:          eventType,
		ResourceType:  "volume",
		ResourceID:    volumeName,
		ResourceName:  volumeName,
		UserID:        actor.ID,
		Username:      actor.Username,
		EnvironmentID: "0",
		Metadata:      metadata,
	}); err != nil {
		slog.WarnContext(ctx, "could not log volume backup event", "volume", volumeName, "action", metadata["action"], "error", err)
	}
}

func (s *Service) createBackupTempContainerWithMount(ctx context.Context, backupMount mobyMount.Mount) (string, func(), error) {
	helperImage, err := s.deps.HelperImage(ctx)
	if err != nil {
		return "", nil, err
	}
	return backupInternal.StartHelper(ctx, s.deps.Docker, helperImage, []mobyMount.Mount{backupMount})
}

func (s *Service) createBackupTempContainer(ctx context.Context, target string, readOnly bool) (string, func(), error) {
	slog.DebugContext(ctx, "volume service: create backup temp container", "target", target, "readOnly", readOnly)
	dockerClient, err := s.deps.Docker.GetClient(ctx)
	if err != nil {
		return "", nil, err
	}
	backupMount, err := s.deps.Repository.StorageMount(ctx, dockerClient, target, readOnly)
	if err != nil {
		return "", nil, err
	}
	return s.createBackupTempContainerWithMount(ctx, backupMount)
}

func runSnapshots(entry *types.VolumeBackup) backupInternal.RunSnapshots {
	return backupInternal.RunSnapshots{
		LocalID:          &entry.LocalSnapshotID,
		RemoteID:         &entry.RemoteSnapshotID,
		S3DestinationID:  &entry.S3DestinationID,
		Size:             &entry.Size,
		RemoteInstanceID: entry.RemoteInstanceID,
	}
}

func snapshotRun(entry *types.VolumeBackup, plan backupPlan) backupInternal.SnapshotRun {
	return backupInternal.SnapshotRun{
		Snapshots:          runSnapshots(entry),
		RunID:              entry.ID,
		Label:              entry.VolumeName,
		Tags:               []string{backupInternal.RunSnapshotTag(entry.ID)},
		DestinationOptions: backupInternal.DestinationOptions{Local: plan.LocalEnabled, Remote: plan.S3Enabled},
	}
}
