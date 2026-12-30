package environment

import (
	"testing"
	"time"

	"github.com/go-openapi/testify/v2/assert"
	"github.com/go-openapi/testify/v2/require"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
)

func TestEnvironmentService_EnsureLocalEnvironmentAndCache(t *testing.T) {
	ctx := t.Context()
	db := setupEnvironmentServiceTestDB(t)
	cfg := &config.Config{LocalDockerEnabled: true}
	svc := NewEnvironmentService(EnvironmentServiceParams{
		DB:     db,
		Lister: NewLister(ListerParams{DB: db, Config: cfg}),
		Config: cfg,
	})

	require.NoError(t, svc.EnsureLocalEnvironment(ctx, "http://127.0.0.1:41001"))

	env, err := svc.GetEnvironmentByIDCached(ctx, LocalEnvironmentID)
	require.NoError(t, err)
	assert.Equal(t, LocalEnvironmentID, env.ID)
	assert.Equal(t, "http://127.0.0.1:41001", env.ApiUrl)
	assert.True(t, env.Enabled)

	// Update URL on subsequent startup.
	require.NoError(t, svc.EnsureLocalEnvironment(ctx, "http://127.0.0.1:42002"))
	env, err = svc.GetEnvironmentByIDCached(ctx, LocalEnvironmentID)
	require.NoError(t, err)
	assert.Equal(t, "http://127.0.0.1:42002", env.ApiUrl)

	// UpdateEnvironment invalidates cache and notifies runtime watchers.
	changes, unsub := svc.SubscribeRuntimeChanges()
	defer unsub()
	updated, err := svc.UpdateEnvironment(ctx, LocalEnvironmentID, map[string]any{"name": "  My Device  "})
	require.NoError(t, err)
	assert.Equal(t, "My Device", updated.Name)
	assert.Equal(t, "My Device", svc.ResolveEnvironmentName(ctx, LocalEnvironmentID))
	select {
	case <-changes:
	case <-time.After(time.Second):
		t.Fatal("expected runtime change notification")
	}

	// Non-existent ID returns ErrEnvironmentNotFound.
	_, err = svc.GetEnvironmentByIDCached(ctx, "missing")
	require.ErrorIs(t, err, ErrEnvironmentNotFound)
}

func TestEnvironmentService_TestConnectionRejectsNonLocalOrDisabled(t *testing.T) {
	ctx := t.Context()
	db := setupEnvironmentServiceTestDB(t)
	cfg := &config.Config{LocalDockerEnabled: false}
	svc := NewEnvironmentService(EnvironmentServiceParams{
		DB:     db,
		Lister: NewLister(ListerParams{DB: db, Config: cfg}),
		Config: cfg,
	})
	require.NoError(t, svc.EnsureLocalEnvironment(ctx, "http://127.0.0.1:0"))

	status, err := svc.TestConnection(ctx, "remote-1")
	require.ErrorIs(t, err, ErrEnvironmentNotFound)
	assert.Equal(t, string(EnvironmentStatusError), status)

	status, err = svc.TestConnection(ctx, LocalEnvironmentID)
	require.ErrorIs(t, err, common.ErrLocalDockerDisabled)
	assert.Equal(t, string(EnvironmentStatusOffline), status)
}

func TestEnvironmentService_UpdateEnvironmentHeartbeat(t *testing.T) {
	ctx := t.Context()
	db := setupEnvironmentServiceTestDB(t)
	svc := NewEnvironmentService(EnvironmentServiceParams{
		DB:     db,
		Config: &config.Config{LocalDockerEnabled: true},
	})
	require.NoError(t, svc.EnsureLocalEnvironment(ctx, "http://127.0.0.1:0"))

	require.NoError(t, svc.UpdateEnvironmentHeartbeat(ctx, LocalEnvironmentID))
	env, err := svc.GetEnvironmentByID(ctx, LocalEnvironmentID)
	require.NoError(t, err)
	require.NotNil(t, env.LastSeen)

	require.ErrorIs(t, svc.UpdateEnvironmentHeartbeat(ctx, "missing"), ErrEnvironmentNotFound)
}

func TestNormalizeScope(t *testing.T) {
	ctx := t.Context()
	db := setupEnvironmentServiceTestDB(t)
	createTestEnvironment(t, db, LocalEnvironmentID, "Local", "http://127.0.0.1:0")

	ids, err := NormalizeScope(ctx, db, Scope{AllEnvironments: true})
	require.NoError(t, err)
	assert.Nil(t, ids)

	ids, err = NormalizeScope(ctx, db, Scope{EnvironmentIDs: []string{"0", "0"}})
	require.NoError(t, err)
	assert.Equal(t, []string{"0"}, ids)

	_, err = NormalizeScope(ctx, db, Scope{})
	require.ErrorIs(t, err, common.ErrGlobalVariableScopeRequired)

	_, err = NormalizeScope(ctx, db, Scope{EnvironmentIDs: []string{"missing"}})
	require.ErrorIs(t, err, common.ErrGlobalVariableUnknownEnvironment)
}
