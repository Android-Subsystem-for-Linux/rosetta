package policies

import (
	"context"
	"testing"

	"github.com/go-openapi/testify/v2/require"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"

	backupInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/backup"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/jobcontext"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/scheduler/runs"
	francistest "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/francis/testing"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

func TestGlobalProjectBackupRunsLocalProjects(t *testing.T) {
	gormDB, err := gorm.Open(sqlite.Open(":memory:"), &gorm.Config{})
	require.NoError(t, err)
	require.NoError(t, gormDB.AutoMigrate(&backupInternal.Policy{}, &environmentInternal.Environment{}))
	db := &database.DB{DB: gormDB}

	policy := backupInternal.Policy{
		BaseModel:      database.BaseModel{ID: "policy-1"},
		SubjectKind:    backupInternal.PolicyProject,
		SubjectID:      "",
		Schedule:       "0 2 * * *",
		RetentionCount: 5,
		Enabled:        true,
		StopContainers: true,
		LocalEnabled:   true,
		Options: backupInternal.PolicyOptions{
			SelectionMode: types.SystemVolumeSelectionBlocklist,
			ProjectIDs:    []string{"0:local-excluded"},
		},
	}
	require.NoError(t, gormDB.Create(&policy).Error)

	runtime := francistest.New(t)
	gate := runs.NewAdmission(runtime.Service(), t.Name())
	require.NoError(t, gate.Register(runtime))
	francistest.Start(t, runtime)
	engine := backupInternal.NewEngine(gate, nil, nil, func(context.Context, types.BackupRequester) error { return nil })
	t.Cleanup(func() { require.NoError(t, engine.Stop(context.WithoutCancel(t.Context()))) })

	envService := environmentInternal.NewEnvironmentService(environmentInternal.EnvironmentServiceParams{
		DB:     db,
		Config: &config.Config{LocalDockerEnabled: true},
	})

	var localBackedUp []string
	svc := NewService(Dependencies{
		Engine:       engine,
		Policies:     backupInternal.NewPolicies(db),
		Config:       &config.Config{LocalDockerEnabled: true},
		Environments: envService,
		ListProjects: func(context.Context) ([]types.ProjectReference, error) {
			return []types.ProjectReference{
				{ID: "local-proj-1", Name: "local-app"},
				{ID: "local-excluded", Name: "excluded-app"},
			}, nil
		},
		ProjectVolumes: func(context.Context, string, []string) ([]types.ProjectVolume, error) {
			return nil, nil
		},
		BackUp: func(_ context.Context, run ScheduledBackup) error {
			localBackedUp = append(localBackedUp, run.ProjectID)
			return nil
		},
	})

	options, err := svc.GlobalOptions(t.Context())
	require.NoError(t, err)
	require.Len(t, options, 2)
	require.Equal(t, "local-proj-1", options[0].ID)
	require.Equal(t, environmentInternal.LocalEnvironmentID, options[0].EnvironmentID)

	recorded := map[string]types.TargetOutcome{}
	ctx := jobcontext.WithExecution(t.Context(), types.SchedulerRun{}, func(target types.TargetOutcome) error {
		recorded[target.ID] = target
		return nil
	})
	outcome, err := svc.backUpGlobal(ctx, globalRun{PolicyID: policy.ID}, types.SchedulerRun{})
	require.NoError(t, err)
	require.Equal(t, types.RunStatusSucceeded, outcome.Status)
	require.Equal(t, []string{"local-proj-1"}, localBackedUp)
	require.Equal(t, types.RunStatusSucceeded, recorded["local-proj-1"].Status)
}
