package policies

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"log/slog"
	"slices"
	"strings"
	"time"
	"uuid"

	"github.com/italypaleale/francis/actor"
	"github.com/italypaleale/francis/builtin/workflow"
	"golang.org/x/sync/errgroup"

	kit "kit.getarcane.app"

	backupInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/backup"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	s3Internal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/s3"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/entityjobs"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/flow"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/jobcontext"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/runs"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/activity"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	Dependencies struct {
		Engine         *backupInternal.Engine
		Policies       *backupInternal.Policies
		S3Destinations *s3Internal.S3DestinationService
		Settings       *settingsInternal.SettingsService
		Config         *config.Config
		Environments   *environmentInternal.EnvironmentService
		ProjectName    func(ctx context.Context, projectID string) (string, error)
		ListProjects   func(ctx context.Context) ([]types.ProjectReference, error)
		ProjectVolumes func(ctx context.Context, projectID string, keys []string) ([]types.ProjectVolume, error)
		Authorize      func(ctx context.Context, requester types.BackupRequester, permissions ...string) error
		LatestRun      func(ctx context.Context, query, series string) (*types.ProjectBackup, error)
		Resume         func(ctx context.Context, previous types.SchedulerRun, requester *types.BackupRequester, recoveryData []byte) error
		BackUp         func(ctx context.Context, run ScheduledBackup) error
		Expire         func(ctx context.Context, seriesID string, keep int) error
		Ctx            context.Context
		Scheduler      types.DynamicScheduler
		Admission      *runs.Admission
	}

	ScheduledBackup struct {
		Read      func(ctx context.Context) (types.CreateProjectBackupRequest, error)
		Retain    func(ctx context.Context)
		Requester *types.BackupRequester
		ProjectID string
		SeriesID  string
	}

	Service struct {
		deps      Dependencies
		jobs      *entityjobs.Registry
		flow      *flow.Engine
		scheduled *flow.Workflow
		global    *flow.Workflow
	}

	scheduledRun struct {
		PolicyID string `json:"policyId"`
	}

	globalRun struct {
		Requester *types.BackupRequester           `json:"requester,omitempty"`
		Policy    *types.GlobalProjectBackupPolicy `json:"policy,omitempty"`
		PolicyID  string                           `json:"policyId"`
		Claim     string                           `json:"claim,omitempty"`
	}
)

const (
	globalAdmissionScope     = "global-project-backup"
	optionVolumesConcurrency = 8
)

var (
	errPolicyGone     = errors.New("backup policy disabled or deleted")
	errProjectSkipped = errors.New("the project is no longer selected or has its own enabled backup policy")
	errGlobalRunning  = common.Classify(common.ErrConflict, errors.New("this global project backup is already running"))
	StopPermissions   = []string{authz.PermProjectsDown, authz.PermProjectsDeploy}
)

func NewService(deps Dependencies) *Service {
	return &Service{
		deps: deps,
		jobs: entityjobs.New(entityjobs.Config{
			Lifecycle: deps.Ctx,
			Scheduler: deps.Scheduler,
			Admission: deps.Admission,
			JobPrefix: "project-backup:",
		}),
	}
}

func (s *Service) RegisterWorkflows(engine *flow.Engine) error {
	var err error
	s.flow = engine
	s.scheduled, err = engine.Define(flow.Definition{
		Name:        "project-backup-policy",
		Version:     1,
		Fingerprint: "34380becc92f77613e0b2782355044258bdd8a698d1c8018fe9bb6d6c8c28d98",
		Concurrency: 4,
		Timeout:     24 * time.Hour,
		Activity: activity.StartRequest{
			Type: types.ActivityTypeResourceAction, ResourceType: new("project"), StartedBy: &types.SystemUser,
			Step: "Creating scheduled backup", LatestMessage: "Creating scheduled project backup",
		},
		Labels: map[string]string{"backup": "Creating scheduled backup"},
		Steps:  []workflow.StepSpec{workflow.Step("backup", engine.Handler(s.runScheduled), workflow.WithMaxAttempts(1))},
	})
	if err != nil {
		return err
	}
	s.global, err = engine.Define(flow.Definition{
		Name:        "project-backup-global",
		Version:     1,
		Fingerprint: "c0c2d26db776e2d391a2856a2b0fa1d0d22bfa8a49362169b6a24c458c2516f9",
		Concurrency: 4,
		Timeout:     24 * time.Hour,
		Activity: activity.StartRequest{
			Type: types.ActivityTypeResourceAction, EnvironmentID: "0", ResourceType: new("project"), ResourceName: new("Projects"),
			StartedBy: &types.SystemUser, Step: "Backing up projects", LatestMessage: "Creating project backups",
		},
		Labels: map[string]string{"backup": "Backing up projects"},
		Steps:  []workflow.StepSpec{workflow.Step("backup", engine.Handler(s.runGlobal), workflow.WithMaxAttempts(1))},
	})
	return err
}

func (s *Service) Policies(ctx context.Context, projectID string) (types.ProjectBackupPolicyCollection, error) {
	policies, err := s.deps.Policies.List(ctx, backupInternal.PolicyProject, projectID)
	if err != nil {
		return types.ProjectBackupPolicyCollection{}, err
	}
	destinations := s.deps.S3Destinations.DestinationsByID(ctx)
	dtos := make([]types.ProjectBackupPolicy, 0, len(policies))
	for i := range policies {
		lastRun, latestErr := s.deps.LatestRun(ctx, "policy_id = ?", policies[i].ID)
		if latestErr != nil {
			return types.ProjectBackupPolicyCollection{}, latestErr
		}
		dtos = append(dtos, types.ProjectBackupPolicy{ //exhaustruct:enforce
			LastRun:           lastRun,
			ID:                policies[i].ID,
			ProjectID:         policies[i].SubjectID,
			Schedule:          policies[i].Schedule,
			S3DestinationID:   policies[i].S3DestinationID,
			S3DestinationName: destinations[policies[i].S3DestinationID].Name,
			Volumes:           policies[i].Options.Volumes,
			RetentionCount:    policies[i].RetentionCount,
			Enabled:           policies[i].Enabled,
			StopContainers:    policies[i].StopContainers,
			LocalEnabled:      policies[i].LocalEnabled,
			S3Enabled:         policies[i].S3Enabled,
		})
	}
	return types.ProjectBackupPolicyCollection{Policies: dtos, S3Available: len(destinations) > 0}, nil
}

func (s *Service) UpdatePolicies(ctx context.Context, requester types.BackupRequester, projectID string, updates []types.UpdateProjectBackupPolicy) (types.ProjectBackupPolicyCollection, error) {
	if _, err := s.deps.ProjectName(ctx, projectID); err != nil {
		return types.ProjectBackupPolicyCollection{}, err
	}
	reconcile := backupInternal.PolicyReconciliation[types.UpdateProjectBackupPolicy]{
		Kind:      backupInternal.PolicyProject,
		SubjectID: projectID,
		Domain:    "project",
		UpdateID:  func(update types.UpdateProjectBackupPolicy) string { return update.ID },
		Build: func(ctx context.Context, policy *backupInternal.Policy, update types.UpdateProjectBackupPolicy) error {
			normalized, validateErr := backupInternal.ValidatePolicyUpdate(ctx, "project", update.UpdateBackupPolicy, s.deps.S3Destinations)
			if validateErr != nil {
				return common.Classify(common.ErrValidation, validateErr)
			}
			if *cmp.Or(update.StopContainers, new(true)) {
				if permErr := common.Classify(common.ErrForbidden, middleware.RequireResourcePermissions(ctx, requester.EnvironmentID, authz.ResourceTypeProject, projectID, StopPermissions)); permErr != nil {
					return permErr
				}
			}
			volumes := slices.Clone(update.Volumes)
			slices.Sort(volumes)
			volumes = slices.Compact(volumes)
			if volumes != nil && (policy.Options.Volumes == nil || !slices.Equal(volumes, policy.Options.Volumes)) {
				if _, checkErr := s.deps.ProjectVolumes(ctx, projectID, volumes); checkErr != nil {
					return checkErr
				}
			}
			*policy = backupInternal.Policy{ //exhaustruct:enforce
				BaseModel:       policy.BaseModel,
				SubjectKind:     backupInternal.PolicyProject,
				SubjectID:       projectID,
				Schedule:        normalized.Schedule,
				S3DestinationID: normalized.S3DestinationID,
				Options: backupInternal.PolicyOptions{
					Volumes:         volumes,
					SelectionMode:   "",
					EnvironmentIDs:  nil,
					ProjectIDs:      nil,
					VolumeSelection: "",
					ProjectVolumes:  nil,
					VolumeNames:     nil,
					IgnoreAnonymous: false,
				},
				RetentionCount: normalized.RetentionCount,
				Enabled:        normalized.Enabled,
				StopContainers: *cmp.Or(update.StopContainers, new(true)),
				LocalEnabled:   normalized.LocalEnabled,
				S3Enabled:      normalized.S3Enabled,
			}
			return nil
		},
		Unregister: s.jobs.Unregister,
		Reschedule: s.reschedule,
	}
	if runErr := s.deps.Policies.Reconcile(ctx, reconcile, updates); runErr != nil {
		return types.ProjectBackupPolicyCollection{}, runErr
	}
	if _, err := s.deps.ProjectName(ctx, projectID); errors.Is(err, common.ErrNotFound) {
		s.Remove(ctx, projectID)
		return types.ProjectBackupPolicyCollection{}, err
	}
	return s.Policies(ctx, projectID)
}

func (s *Service) RegisterJobsOnStartup(ctx context.Context) {
	if err := s.removeOrphaned(ctx); err != nil {
		slog.WarnContext(ctx, "Failed to remove the backup policies of deleted projects", "error", err)
	}
	policies, err := s.deps.Policies.AllEnabled(ctx, backupInternal.PolicyProject)
	if err != nil {
		slog.ErrorContext(ctx, "Failed to load scheduled project backups", "error", err)
		return
	}
	for i := range policies {
		s.reschedule(ctx, &policies[i])
	}
	slog.InfoContext(ctx, "Registered scheduled project backup jobs", "count", len(policies))
}

func (s *Service) Remove(ctx context.Context, projectID string) {
	policies, err := s.deps.Policies.Remove(ctx, backupInternal.PolicyProject, projectID)
	for i := range policies {
		s.jobs.Unregister(ctx, policies[i].ID)
	}
	if err != nil {
		slog.WarnContext(ctx, "Failed to delete the backup policies of a deleted project", "projectId", projectID, "error", err)
	}
}

func (s *Service) removeOrphaned(ctx context.Context) error {
	subjects, err := s.deps.Policies.Subjects(ctx, backupInternal.PolicyProject)
	if err != nil || len(subjects) == 0 {
		return err
	}
	references, err := s.deps.ListProjects(ctx)
	if err != nil {
		return err
	}
	for _, projectID := range subjects {
		if !slices.ContainsFunc(references, func(project types.ProjectReference) bool { return project.ID == projectID }) {
			s.Remove(ctx, projectID)
		}
	}
	return nil
}

func (s *Service) Managed(ctx context.Context) (map[string]bool, error) {
	if err := s.removeOrphaned(ctx); err != nil {
		return nil, err
	}
	policyIDs, err := s.deps.Policies.IDs(ctx, backupInternal.PolicyProject)
	if err != nil {
		return nil, err
	}
	globals, err := s.deps.Policies.List(ctx, backupInternal.PolicyProject, "")
	if err != nil {
		return nil, err
	}
	references, err := s.deps.ListProjects(ctx)
	if err != nil {
		return nil, err
	}
	managed := make(map[string]bool, len(policyIDs))
	for _, policyID := range policyIDs {
		managed[policyID] = true
	}
	for _, policy := range globals {
		for _, project := range selectProjects(policy, s.localEnvironmentID(), references) {
			managed[seriesID(policy.ID, project.ID)] = true
		}
	}
	return managed, nil
}

func (s *Service) reschedule(ctx context.Context, policy *backupInternal.Policy) {
	if policy.SubjectID == "" {
		s.rescheduleGlobal(ctx, policy)
		return
	}
	if !policy.Enabled {
		s.jobs.Unregister(ctx, policy.ID)
		return
	}
	policyID, projectID := policy.ID, policy.SubjectID
	name, err := s.deps.ProjectName(ctx, projectID)
	if err != nil {
		slog.WarnContext(ctx, "Failed to load the name of a project with a backup policy", "projectId", projectID, "error", err)
	}
	s.jobs.Add(ctx, &flow.Job{
		Engine:   s.flow,
		Workflow: s.scheduled,
		JobName:  s.jobs.JobName(policyID),
		Payload:  scheduledRun{PolicyID: policyID},
		Activity: activity.StartRequest{
			ResourceID: new(projectID), ResourceName: new(cmp.Or(name, projectID)),
			Metadata: database.JSON{
				"action": "scheduled_project_backup", "policyId": policyID, "schedule": policy.Schedule, "projectId": projectID,
				"retentionCount": policy.RetentionCount, "stopContainers": policy.StopContainers,
				"localEnabled": policy.LocalEnabled, "s3Enabled": policy.S3Enabled, "s3DestinationId": policy.S3DestinationID,
			},
		},
		ScheduleFn:  s.deps.Policies.Schedule(policyID, policy.Schedule),
		ShouldRunFn: func(context.Context) bool { return s.deps.Config.LocalDockerEnabled },
		FallbackFn: func(ctx context.Context, previous types.SchedulerRun) (types.SchedulerOutcome, error) {
			outcome, resumed, resumeErr := s.resumeScheduled(ctx, previous, policyID)
			if resumed || resumeErr != nil {
				return outcome, resumeErr
			}
			return types.SchedulerOutcome{Status: types.RunStatusFailed, Message: "Scheduled backup was interrupted; it runs again at its next scheduled time"}, nil
		},
	})
}

func (s *Service) runScheduled(ctx context.Context, t flow.Task) (any, error) {
	var input scheduledRun
	if decodeErr := t.Payload(&input); decodeErr != nil {
		return nil, decodeErr
	}
	previous, _ := jobcontext.Run(ctx)
	if outcome, resumed, resumeErr := s.resumeScheduled(ctx, previous, input.PolicyID); resumed || resumeErr != nil {
		return outcome, resumeErr
	}
	canceled := types.SchedulerOutcome{Status: types.RunStatusCanceled, Message: "Backup policy disabled or deleted"}
	policy, err := s.deps.Policies.Enabled(ctx, input.PolicyID)
	if err != nil {
		return nil, err
	}
	if policy == nil {
		return canceled, nil
	}
	remoteDisabled := false
	err = s.deps.BackUp(ctx, ScheduledBackup{
		ProjectID: policy.SubjectID,
		SeriesID:  policy.ID,
		Read: func(ctx context.Context) (types.CreateProjectBackupRequest, error) {
			request, disabled, readErr := s.scheduledPolicy(ctx, policy.ID)
			remoteDisabled = remoteDisabled || disabled
			return request, readErr
		},
		Retain: func(ctx context.Context) { s.retain(ctx, policy, policy.SubjectID, policy.ID) },
	})
	switch {
	case errors.Is(err, errPolicyGone):
		return canceled, nil
	case errors.Is(err, backupInternal.ErrRemoteOnlyDisabled):
		return types.SchedulerOutcome{Status: types.RunStatusNeedsAttention, Message: backupInternal.RemoteDisabledMessage}, nil
	case err != nil:
		slog.ErrorContext(ctx, "Scheduled project backup failed", "projectId", policy.SubjectID, "policyId", policy.ID, "error", err)
		return nil, err
	case remoteDisabled:
		return types.SchedulerOutcome{Status: types.RunStatusPartial, Message: backupInternal.RemoteDisabledMessage}, nil
	}
	return types.SchedulerOutcome{Status: types.RunStatusSucceeded, Message: "Scheduled project backup created successfully"}, nil
}

func (s *Service) resumeScheduled(ctx context.Context, previous types.SchedulerRun, policyID string) (types.SchedulerOutcome, bool, error) {
	index := slices.IndexFunc(previous.Outcome.Targets, func(target types.TargetOutcome) bool {
		return target.ResourceType == backupInternal.ProjectTargetType && len(target.RecoveryData) > 0
	})
	if index < 0 {
		return types.SchedulerOutcome{}, false, nil
	}
	target := previous.Outcome.Targets[index]
	err := s.deps.Resume(ctx, previous, nil, target.RecoveryData)
	switch {
	case errors.Is(err, backupInternal.ErrBackupSettled):
		return types.SchedulerOutcome{}, false, nil
	case err != nil:
		return types.SchedulerOutcome{}, true, err
	}
	s.retain(ctx, &backupInternal.Policy{ID: policyID, SubjectID: target.ID}, target.ID, policyID)
	return types.SchedulerOutcome{Status: types.RunStatusSucceeded, Message: "Scheduled project backup created successfully"}, true, nil
}

func (s *Service) scheduledPolicy(ctx context.Context, policyID string) (types.CreateProjectBackupRequest, bool, error) {
	policy, err := s.deps.Policies.Enabled(ctx, policyID)
	if err != nil {
		return types.CreateProjectBackupRequest{}, false, err
	}
	if policy == nil {
		return types.CreateProjectBackupRequest{}, false, errPolicyGone
	}
	disabled, err := s.checkRemote(ctx, policy)
	if err != nil {
		return types.CreateProjectBackupRequest{}, disabled, err
	}
	return types.CreateProjectBackupRequest{
		StopContainers:  new(policy.StopContainers),
		Destination:     backupInternal.Destination(backupInternal.DestinationOptions{Local: policy.LocalEnabled, Remote: policy.S3Enabled}),
		S3DestinationID: policy.S3DestinationID,
		Volumes:         policy.Options.Volumes,
	}, disabled, nil
}

func (s *Service) checkRemote(ctx context.Context, policy *backupInternal.Policy) (bool, error) {
	return s.deps.Policies.CheckRemote(ctx, policy, backupInternal.RemoteCheck{
		S3Destinations: s.deps.S3Destinations,
		Settings:       s.deps.Settings,
		Reschedule:     s.reschedule,
	})
}

func (s *Service) retain(ctx context.Context, policy *backupInternal.Policy, projectID, seriesID string) {
	current, err := s.deps.Policies.Get(ctx, backupInternal.PolicyProject, policy.SubjectID, policy.ID)
	if err == nil && current != nil && current.RetentionCount > 0 {
		err = s.deps.Expire(ctx, seriesID, current.RetentionCount)
	}
	if err != nil {
		slog.ErrorContext(ctx, "Project backup retention failed", "projectId", projectID, "policyId", seriesID, "error", err)
	}
}

func seriesID(policyID, projectID string) string {
	return types.GlobalProjectPolicyPrefix + policyID + ":" + projectID
}

func (s *Service) localEnvironmentID() string {
	if s.deps.Config.AgentEnabled {
		return ""
	}
	return environmentInternal.LocalEnvironmentID
}

func parseProjectKey(raw string) (envID, projectID string) {
	if env, id, ok := strings.Cut(raw, ":"); ok && env != "" && id != "" {
		return env, id
	}
	return "", raw
}

func matchesProjectSelection(policy backupInternal.Policy, envID, projectID string) bool {
	listed := slices.ContainsFunc(policy.Options.ProjectIDs, func(entry string) bool {
		entryEnv, entryID := parseProjectKey(entry)
		if entryID != projectID {
			return false
		}
		return entryEnv == envID || (entryEnv == "" && (envID == "" || envID == environmentInternal.LocalEnvironmentID))
	})
	return policy.Options.SelectionMode.Selects(listed)
}

func selectProjects(policy backupInternal.Policy, envID string, references []types.ProjectReference) []types.ProjectReference {
	selected := make([]types.ProjectReference, 0, len(references))
	for _, project := range references {
		if matchesProjectSelection(policy, envID, project.ID) {
			selected = append(selected, project)
		}
	}
	return selected
}

func scopeProjectIDsForEnvironment(projectIDs []string, envID string) []string {
	var scoped []string
	for _, entry := range projectIDs {
		entryEnv, entryID := parseProjectKey(entry)
		if entryEnv == envID {
			scoped = append(scoped, entryID)
		}
	}
	return scoped
}

func scopeProjectVolumesForEnvironment(volumes []types.GlobalProjectVolume, envID string) []types.GlobalProjectVolume {
	var scoped []types.GlobalProjectVolume
	for _, volume := range volumes {
		if volume.EnvironmentID == envID {
			scoped = append(scoped, types.GlobalProjectVolume{ProjectID: volume.ProjectID, Key: volume.Key})
		}
	}
	return scoped
}

func (s *Service) GlobalPolicies(ctx context.Context) (types.GlobalProjectBackupPolicyCollection, error) {
	policies, err := s.deps.Policies.List(ctx, backupInternal.PolicyProject, "")
	if err != nil {
		return types.GlobalProjectBackupPolicyCollection{}, err
	}
	destinations := s.deps.S3Destinations.DestinationsByID(ctx)
	dtos := make([]types.GlobalProjectBackupPolicy, 0, len(policies))
	for _, policy := range policies {
		lastRun, latestErr := s.deps.LatestRun(ctx, "policy_id LIKE ?", seriesID(policy.ID, "%"))
		if latestErr != nil {
			return types.GlobalProjectBackupPolicyCollection{}, latestErr
		}
		dtos = append(dtos, types.GlobalProjectBackupPolicy{ //exhaustruct:enforce
			LastRun:           lastRun,
			ID:                policy.ID,
			Schedule:          policy.Schedule,
			S3DestinationID:   policy.S3DestinationID,
			S3DestinationName: destinations[policy.S3DestinationID].Name,
			SelectionMode:     policy.Options.SelectionMode,
			ProjectIDs:        policy.Options.ProjectIDs,
			VolumeSelection:   cmp.Or(policy.Options.VolumeSelection, types.SystemVolumeSelectionAll),
			Volumes:           policy.Options.ProjectVolumes,
			RetentionCount:    policy.RetentionCount,
			Enabled:           policy.Enabled,
			StopContainers:    policy.StopContainers,
			LocalEnabled:      policy.LocalEnabled,
			S3Enabled:         policy.S3Enabled,
		})
	}
	return types.GlobalProjectBackupPolicyCollection{Policies: dtos}, nil
}

func (s *Service) UpdateGlobalPolicies(ctx context.Context, requester types.BackupRequester, updates []types.UpdateGlobalProjectBackupPolicy) (types.GlobalProjectBackupPolicyCollection, error) {
	reconcile := backupInternal.PolicyReconciliation[types.UpdateGlobalProjectBackupPolicy]{
		Kind:              backupInternal.PolicyProject,
		Domain:            "global project",
		AllowCreateWithID: s.deps.Config.AgentEnabled,
		UpdateID:          func(update types.UpdateGlobalProjectBackupPolicy) string { return update.ID },
		Build: func(ctx context.Context, policy *backupInternal.Policy, update types.UpdateGlobalProjectBackupPolicy) error {
			if !update.SelectionMode.Valid() {
				return common.Classify(common.ErrValidation, errors.New("selectionMode must be all, allowlist, or blocklist"))
			}
			volumeSelection := cmp.Or(update.VolumeSelection, types.SystemVolumeSelectionAll)
			if !volumeSelection.Valid() {
				return common.Classify(common.ErrValidation, errors.New("volumeSelectionMode must be all, allowlist, or blocklist"))
			}
			normalized, validateErr := backupInternal.ValidatePolicyUpdate(ctx, "project", update.UpdateBackupPolicy, s.deps.S3Destinations)
			if validateErr != nil {
				return common.Classify(common.ErrValidation, validateErr)
			}
			if *cmp.Or(update.StopContainers, new(true)) {
				if authorizeErr := s.deps.Authorize(ctx, requester, StopPermissions...); authorizeErr != nil {
					return authorizeErr
				}
			}
			projectIDs := kit.Unique(kit.TrimNonEmpty(update.ProjectIDs))
			slices.Sort(projectIDs)
			volumes := kit.Unique(update.Volumes)
			slices.SortFunc(volumes, func(a, b types.GlobalProjectVolume) int {
				return cmp.Or(cmp.Compare(a.EnvironmentID, b.EnvironmentID), cmp.Compare(a.ProjectID, b.ProjectID), cmp.Compare(a.Key, b.Key))
			})
			*policy = backupInternal.Policy{ //exhaustruct:enforce
				BaseModel:       policy.BaseModel,
				SubjectKind:     backupInternal.PolicyProject,
				SubjectID:       "",
				Schedule:        normalized.Schedule,
				S3DestinationID: normalized.S3DestinationID,
				Options: backupInternal.PolicyOptions{
					Volumes:         nil,
					SelectionMode:   update.SelectionMode,
					EnvironmentIDs:  nil,
					ProjectIDs:      kit.Ternary(update.SelectionMode == types.SystemVolumeSelectionAll, nil, projectIDs),
					VolumeSelection: volumeSelection,
					ProjectVolumes:  kit.Ternary(volumeSelection == types.SystemVolumeSelectionAll, nil, volumes),
					VolumeNames:     nil,
					IgnoreAnonymous: false,
				},
				RetentionCount: normalized.RetentionCount,
				Enabled:        normalized.Enabled,
				StopContainers: *cmp.Or(update.StopContainers, new(true)),
				LocalEnabled:   normalized.LocalEnabled,
				S3Enabled:      normalized.S3Enabled,
			}
			return nil
		},
		Unregister: func(ctx context.Context, policyID string) {
			s.jobs.Unregister(ctx, types.GlobalProjectPolicyPrefix+policyID)
		},
		Reschedule: s.rescheduleGlobal,
	}
	if runErr := s.deps.Policies.Reconcile(ctx, reconcile, updates); runErr != nil {
		return types.GlobalProjectBackupPolicyCollection{}, runErr
	}
	return s.GlobalPolicies(ctx)
}

func (s *Service) GlobalOptions(ctx context.Context) ([]types.GlobalProjectBackupOption, error) {
	var options []types.GlobalProjectBackupOption
	if s.deps.Config.LocalDockerEnabled {
		localTag := types.EnvironmentTag{
			EnvironmentID:   environmentInternal.LocalEnvironmentID,
			EnvironmentName: s.deps.Environments.ResolveEnvironmentName(ctx, environmentInternal.LocalEnvironmentID),
		}
		localOptions, err := s.localGlobalOptions(ctx, localTag)
		if err != nil {
			return nil, err
		}
		options = append(options, localOptions...)
	}
	policies, err := s.deps.Policies.List(ctx, backupInternal.PolicyProject, "")
	if err != nil {
		return nil, err
	}
	for _, policy := range policies {
		for _, entry := range policy.Options.ProjectIDs {
			entryEnv, projectID := parseProjectKey(entry)
			envID := entryEnv
			if envID == "" && !s.deps.Config.AgentEnabled {
				envID = environmentInternal.LocalEnvironmentID
			}
			if !slices.ContainsFunc(options, func(option types.GlobalProjectBackupOption) bool {
				return option.ID == projectID && (option.EnvironmentID == envID || (option.EnvironmentID == "" && envID == ""))
			}) {
				var envTag types.EnvironmentTag
				if envID != "" {
					envTag = types.EnvironmentTag{
						EnvironmentID:   envID,
						EnvironmentName: s.deps.Environments.ResolveEnvironmentName(ctx, envID),
					}
				}
				options = append(options, types.GlobalProjectBackupOption{
					EnvironmentTag: envTag,
					ID:             projectID,
					Name:           projectID,
				})
			}
		}
	}
	return options, nil
}

func (s *Service) localGlobalOptions(ctx context.Context, envTag types.EnvironmentTag) ([]types.GlobalProjectBackupOption, error) {
	references, err := s.deps.ListProjects(ctx)
	if err != nil {
		return nil, err
	}
	options := make([]types.GlobalProjectBackupOption, len(references))
	var group errgroup.Group
	group.SetLimit(optionVolumesConcurrency)
	for i, project := range references {
		group.Go(func() error {
			volumes, volumeErr := s.deps.ProjectVolumes(ctx, project.ID, nil)
			if volumeErr != nil {
				slog.WarnContext(ctx, "Failed to list the volumes of a project for backup selection", "projectId", project.ID, "error", volumeErr)
			}
			options[i] = types.GlobalProjectBackupOption{ //exhaustruct:enforce
				EnvironmentTag: envTag,
				ID:             project.ID,
				Name:           project.Name,
				Volumes: slices.DeleteFunc(volumes, func(volume types.ProjectVolume) bool {
					return !volume.Included && !volume.Missing && volume.Kind != types.ProjectVolumeBind
				}),
				Available: volumeErr == nil,
			}
			return ctx.Err()
		})
	}
	if waitErr := group.Wait(); waitErr != nil {
		return nil, waitErr
	}
	return options, nil
}

func (s *Service) StartGlobal(ctx context.Context, user types.Actor, request types.RunGlobalProjectBackupsRequest) (types.BackupRunAccepted, error) {
	requester := backupInternal.NewRequester(ctx, user, "0", authz.PermSystemBackupsCreate)
	if err := s.deps.Engine.Authorize(ctx, requester); err != nil {
		return types.BackupRunAccepted{}, err
	}
	policyID := request.PolicyID
	var forwarded *types.GlobalProjectBackupPolicy
	if s.deps.Config.AgentEnabled && request.Policy != nil {
		if !s.deps.Config.LocalDockerEnabled {
			return types.BackupRunAccepted{}, common.ErrLocalDockerDisabled
		}
		policyID = cmp.Or(policyID, request.Policy.ID)
		if policyID == "" {
			return types.BackupRunAccepted{}, common.Classify(common.ErrValidation, errors.New("policyId is required"))
		}
		if !request.Policy.SelectionMode.Valid() {
			return types.BackupRunAccepted{}, common.Classify(common.ErrValidation, errors.New("selectionMode must be all, allowlist, or blocklist"))
		}
		if !cmp.Or(request.Policy.VolumeSelection, types.SystemVolumeSelectionAll).Valid() {
			return types.BackupRunAccepted{}, common.Classify(common.ErrValidation, errors.New("volumeSelectionMode must be all, allowlist, or blocklist"))
		}
		forwarded = request.Policy
	} else {
		if s.deps.Config.AgentEnabled && !s.deps.Config.LocalDockerEnabled {
			return types.BackupRunAccepted{}, common.ErrLocalDockerDisabled
		}
		policy, err := s.deps.Policies.Get(ctx, backupInternal.PolicyProject, "", policyID)
		switch {
		case err != nil:
			return types.BackupRunAccepted{}, err
		case policy == nil:
			return types.BackupRunAccepted{}, common.Classify(common.ErrNotFound, errors.New("global project backup policy not found"))
		case !policy.Enabled:
			return types.BackupRunAccepted{}, common.Classify(common.ErrValidation, errors.New("enable the backup policy before running it"))
		}
	}
	lease, admitted, err := s.deps.Engine.TryAcquireRun(ctx, globalAdmissionScope, policyID)
	switch {
	case err != nil:
		return types.BackupRunAccepted{}, err
	case !admitted:
		return types.BackupRunAccepted{}, errGlobalRunning
	}
	input := globalRun{
		Requester: &requester,
		Policy:    forwarded,
		PolicyID:  policyID,
		Claim:     uuid.NewV7().String(),
	}
	releaseHeld := s.deps.Engine.Hold(globalAdmissionScope, policyID, input.Claim, lease)
	activityID, err := s.flow.Submit(ctx, s.global, input, activity.StartRequest{
		StartedBy: &user,
		Metadata:  database.JSON{"action": "run_project_backups", "policyId": policyID},
	})
	if err != nil {
		releaseHeld(ctx)
		return types.BackupRunAccepted{}, err
	}
	go func() {
		background := context.WithoutCancel(ctx)
		_, _ = s.flow.Wait(background, s.global, activityID)
		releaseHeld(background)
	}()
	return types.BackupRunAccepted{ActivityID: activityID, Status: "running"}, nil
}

func (s *Service) rescheduleGlobal(ctx context.Context, policy *backupInternal.Policy) {
	if s.deps.Config.AgentEnabled {
		return
	}
	jobID := types.GlobalProjectPolicyPrefix + policy.ID
	if !policy.Enabled {
		s.jobs.Unregister(ctx, jobID)
		return
	}
	policyID := policy.ID
	s.jobs.Add(ctx, &flow.Job{
		Engine:   s.flow,
		Workflow: s.global,
		JobName:  s.jobs.JobName(jobID),
		Payload:  globalRun{PolicyID: policyID},
		Activity: activity.StartRequest{
			Metadata: database.JSON{"action": "scheduled_project_backups", "policyId": policyID, "schedule": policy.Schedule},
		},
		ScheduleFn:  s.deps.Policies.Schedule(policyID, policy.Schedule),
		ShouldRunFn: func(context.Context) bool { return !s.deps.Config.AgentEnabled },
		FallbackFn: func(ctx context.Context, previous types.SchedulerRun) (types.SchedulerOutcome, error) {
			return s.backUpGlobal(ctx, globalRun{PolicyID: policyID}, previous)
		},
	})
}

func (s *Service) runGlobal(ctx context.Context, t flow.Task) (any, error) {
	var input globalRun
	if err := t.Payload(&input); err != nil {
		return nil, err
	}
	previous, _ := jobcontext.Run(ctx)
	return s.backUpGlobal(ctx, input, previous)
}

func policyFromGlobalDTO(dto types.GlobalProjectBackupPolicy) *backupInternal.Policy {
	return &backupInternal.Policy{ //exhaustruct:enforce
		BaseModel:       database.BaseModel{ID: dto.ID, CreatedAt: time.Time{}, UpdatedAt: nil},
		SubjectKind:     backupInternal.PolicyProject,
		SubjectID:       "",
		Schedule:        dto.Schedule,
		S3DestinationID: dto.S3DestinationID,
		Options: backupInternal.PolicyOptions{ //exhaustruct:enforce
			Volumes:         nil,
			SelectionMode:   cmp.Or(dto.SelectionMode, types.SystemVolumeSelectionAll),
			EnvironmentIDs:  nil,
			ProjectIDs:      dto.ProjectIDs,
			VolumeSelection: cmp.Or(dto.VolumeSelection, types.SystemVolumeSelectionAll),
			ProjectVolumes:  dto.Volumes,
			VolumeNames:     nil,
			IgnoreAnonymous: false,
		},
		RetentionCount: dto.RetentionCount,
		Enabled:        true,
		StopContainers: dto.StopContainers,
		LocalEnabled:   dto.LocalEnabled,
		S3Enabled:      dto.S3Enabled,
	}
}

func (s *Service) retainPolicy(ctx context.Context, policy *backupInternal.Policy, projectID, series string, forwarded bool) {
	if !forwarded {
		s.retain(ctx, policy, projectID, series)
		return
	}
	if policy.RetentionCount > 0 {
		if err := s.deps.Expire(ctx, series, policy.RetentionCount); err != nil {
			slog.ErrorContext(ctx, "Project backup retention failed", "projectId", projectID, "policyId", series, "error", err)
		}
	}
}

func (s *Service) loadGlobalPolicy(ctx context.Context, input globalRun) (*backupInternal.Policy, bool, error) {
	if s.deps.Config.AgentEnabled && input.Policy != nil {
		return policyFromGlobalDTO(*input.Policy), true, nil
	}
	policy, err := s.deps.Policies.Get(ctx, backupInternal.PolicyProject, "", input.PolicyID)
	return policy, false, err
}

func (s *Service) backUpGlobal(ctx context.Context, input globalRun, previous types.SchedulerRun) (types.SchedulerOutcome, error) {
	canceled := types.SchedulerOutcome{Status: types.RunStatusCanceled, Message: "Backup policy disabled or deleted"}
	lease, admitted, err := s.deps.Engine.AcquireRun(ctx, globalAdmissionScope, input.PolicyID, input.Claim)
	if err == nil && !admitted {
		if input.Claim != "" {
			return types.SchedulerOutcome{}, errGlobalRunning
		}
		lease, err = s.deps.Engine.AwaitRun(ctx, globalAdmissionScope, input.PolicyID)
	}
	if err != nil {
		return types.SchedulerOutcome{}, err
	}
	defer lease.Release(context.WithoutCancel(ctx))
	finished := make(map[string]types.TargetOutcome)
	report := func(projectID string, backupErr error) error {
		status, message := types.RunStatusSucceeded, ""
		switch {
		case errors.Is(backupErr, errProjectSkipped):
			status, message = types.RunStatusSkipped, backupErr.Error()
		case backupErr != nil:
			slog.ErrorContext(ctx, "Global project backup failed", "projectId", projectID, "policyId", input.PolicyID, "error", backupErr)
			status, message = types.RunStatusFailed, backupErr.Error()
		}
		outcome := types.TargetOutcome{ResourceType: backupInternal.ProjectTargetType, ID: projectID, Status: status, Message: message}
		finished[projectID] = outcome
		return jobcontext.Progress(ctx, outcome)
	}
	resumed, err := s.resumeGlobalTargets(ctx, input, previous, finished, report)
	if err != nil {
		return types.SchedulerOutcome{}, err
	}
	policy, forwarded, err := s.loadGlobalPolicy(ctx, input)
	if err != nil {
		return types.SchedulerOutcome{}, err
	}
	if policy == nil || !policy.Enabled {
		return canceled, nil
	}
	for _, projectID := range resumed {
		s.retainPolicy(ctx, policy, projectID, seriesID(input.PolicyID, projectID), forwarded)
	}
	remoteDisabled := false
	localEnvID := s.localEnvironmentID()
	if s.deps.Config.LocalDockerEnabled {
		references, listErr := s.deps.ListProjects(ctx)
		if listErr != nil {
			return types.SchedulerOutcome{}, listErr
		}
		for _, project := range selectProjects(*policy, localEnvID, references) {
			if _, done := finished[project.ID]; done {
				continue
			}
			series := seriesID(input.PolicyID, project.ID)
			backupErr := s.deps.BackUp(ctx, ScheduledBackup{
				Requester: input.Requester,
				ProjectID: project.ID,
				SeriesID:  series,
				Read: func(ctx context.Context) (types.CreateProjectBackupRequest, error) {
					request, disabled, readErr := s.globalSettings(ctx, input, project.ID, false)
					remoteDisabled = remoteDisabled || disabled
					return request, readErr
				},
				Retain: func(ctx context.Context) { s.retainPolicy(ctx, policy, project.ID, series, forwarded) },
			})
			switch {
			case errors.Is(backupErr, errPolicyGone):
				return canceled, nil
			case errors.Is(backupErr, backupInternal.ErrRemoteOnlyDisabled):
				return types.SchedulerOutcome{Status: types.RunStatusNeedsAttention, Message: backupInternal.RemoteDisabledMessage}, nil
			case ctx.Err() != nil:
				return types.SchedulerOutcome{}, ctx.Err()
			}
			if reportErr := report(project.ID, backupErr); reportErr != nil {
				return types.SchedulerOutcome{}, reportErr
			}
		}
	}
	return globalOutcome(finished, remoteDisabled), nil
}

func (s *Service) resumeGlobalTargets(
	ctx context.Context, input globalRun, previous types.SchedulerRun, finished map[string]types.TargetOutcome, report func(string, error) error,
) ([]string, error) {
	var resumed []string
	for _, target := range previous.Outcome.Targets {
		if target.ResourceType != backupInternal.ProjectTargetType {
			continue
		}
		if target.Status == types.RunStatusSucceeded || target.Status == types.RunStatusSkipped {
			finished[target.ID] = target
			continue
		}
		if target.Status != types.RunStatusRunning {
			continue
		}
		resumeErr := s.deps.Resume(ctx, previous, input.Requester, target.RecoveryData)
		switch {
		case ctx.Err() != nil:
			return nil, ctx.Err()
		case errors.Is(resumeErr, actor.ErrJobRejected):
			return nil, resumeErr
		case errors.Is(resumeErr, backupInternal.ErrBackupSettled):
			continue
		case resumeErr == nil:
			resumed = append(resumed, target.ID)
		}
		if reportErr := report(target.ID, resumeErr); reportErr != nil {
			return nil, reportErr
		}
	}
	return resumed, nil
}

func (s *Service) globalSettings(ctx context.Context, input globalRun, projectID string, sharedPolicy bool) (types.CreateProjectBackupRequest, bool, error) {
	if input.Requester != nil {
		if err := s.deps.Engine.Authorize(ctx, *input.Requester); err != nil {
			return types.CreateProjectBackupRequest{}, false, err
		}
	}
	forwarded := s.deps.Config.AgentEnabled && input.Policy != nil
	var policy *backupInternal.Policy
	if forwarded {
		policy = policyFromGlobalDTO(*input.Policy)
	} else {
		var err error
		policy, err = s.deps.Policies.Get(ctx, backupInternal.PolicyProject, "", input.PolicyID)
		if err != nil {
			return types.CreateProjectBackupRequest{}, false, err
		}
		if policy == nil || !policy.Enabled {
			return types.CreateProjectBackupRequest{}, false, errPolicyGone
		}
	}
	envID := s.localEnvironmentID()
	if !matchesProjectSelection(*policy, envID, projectID) {
		return types.CreateProjectBackupRequest{}, false, errProjectSkipped
	}
	own, err := s.deps.Policies.HasEnabled(ctx, backupInternal.PolicyProject, projectID)
	if err != nil {
		return types.CreateProjectBackupRequest{}, false, err
	}
	if own {
		return types.CreateProjectBackupRequest{}, false, errProjectSkipped
	}
	volumes, err := s.globalVolumes(ctx, policy.Options, envID, projectID)
	if err != nil {
		return types.CreateProjectBackupRequest{}, false, err
	}
	var disabled bool
	if forwarded || sharedPolicy {
		disabled, err = s.deps.Policies.ObserveRemote(ctx, policy, backupInternal.RemoteCheck{
			S3Destinations: s.deps.S3Destinations,
			Settings:       s.deps.Settings,
		})
	} else {
		disabled, err = s.checkRemote(ctx, policy)
	}
	if err != nil {
		return types.CreateProjectBackupRequest{}, disabled, err
	}
	return types.CreateProjectBackupRequest{
		StopContainers:  new(policy.StopContainers),
		Destination:     backupInternal.Destination(backupInternal.DestinationOptions{Local: policy.LocalEnabled, Remote: policy.S3Enabled}),
		S3DestinationID: policy.S3DestinationID,
		Volumes:         volumes,
	}, disabled, nil
}

func (s *Service) globalVolumes(ctx context.Context, options backupInternal.PolicyOptions, envID, projectID string) ([]string, error) {
	selection := cmp.Or(options.VolumeSelection, types.SystemVolumeSelectionAll)
	if selection == types.SystemVolumeSelectionAll {
		return nil, nil
	}
	resolved, err := s.deps.ProjectVolumes(ctx, projectID, nil)
	if err != nil {
		return nil, err
	}
	keys := make([]string, 0, len(resolved))
	for _, volume := range resolved {
		listed := slices.ContainsFunc(options.ProjectVolumes, func(entry types.GlobalProjectVolume) bool {
			if entry.ProjectID != projectID || entry.Key != volume.Key {
				return false
			}
			return entry.EnvironmentID == envID || (entry.EnvironmentID == "" && (envID == "" || envID == environmentInternal.LocalEnvironmentID))
		})
		if (volume.Included || (volume.Kind == types.ProjectVolumeBind && selection == types.SystemVolumeSelectionAllowlist)) && selection.Selects(listed) {
			keys = append(keys, volume.Key)
		}
	}
	return keys, nil
}

func globalOutcome(finished map[string]types.TargetOutcome, remoteDisabled bool) types.SchedulerOutcome {
	succeeded, skipped := 0, 0
	var failures []types.TargetOutcome
	for _, target := range finished {
		switch target.Status {
		case types.RunStatusSucceeded:
			succeeded++
		case types.RunStatusFailed:
			failures = append(failures, target)
		default:
			skipped++
		}
	}
	return types.SchedulerOutcome{
		Status: kit.Ternary(len(failures) > 0 || remoteDisabled, types.RunStatusPartial, types.RunStatusSucceeded),
		Message: cmp.Or(
			kit.Ternary(remoteDisabled, backupInternal.RemoteDisabledMessage, ""),
			kit.Ternary(len(failures) > 0, fmt.Sprintf("%d project backups failed", len(failures)), ""),
			fmt.Sprintf("Backed up %d projects; %d skipped", succeeded, skipped),
		),
		Targets: failures,
	}
}
