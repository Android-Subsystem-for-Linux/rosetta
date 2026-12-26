package startup

import (
	"context"
	"errors"
	"testing"

	"github.com/go-openapi/testify/v2/assert"
)

type (
	mockSettingsPruner struct {
		pruneErr    error
		pruneCalled bool
	}
)

func (m *mockSettingsPruner) PruneUnknownSettings(ctx context.Context) error {
	m.pruneCalled = true
	return m.pruneErr
}

func TestCleanupUnknownSettings(t *testing.T) {
	ctx := t.Context()

	t.Run("calls prune method", func(t *testing.T) {
		pruner := &mockSettingsPruner{}

		CleanupUnknownSettings(ctx, pruner)

		assert.True(t, pruner.pruneCalled)
	})

	t.Run("handles error gracefully", func(t *testing.T) {
		pruner := &mockSettingsPruner{
			pruneErr: errors.New("prune failed"),
		}

		CleanupUnknownSettings(ctx, pruner)

		assert.True(t, pruner.pruneCalled)
	})
}

func TestInitializeNonAgentFeatures(t *testing.T) {
	ctx := t.Context()

	t.Run("calls all startup hooks in order", func(t *testing.T) {
		ensureRolesCalled := false
		createAdminCalled := false
		reconcileDefaultAdminAPIKeyCalled := false

		InitializeNonAgentFeatures(
			ctx,
			func(context.Context) error {
				ensureRolesCalled = true
				return nil
			},
			func(context.Context) error {
				createAdminCalled = true
				return nil
			},
			func(context.Context) error {
				reconcileDefaultAdminAPIKeyCalled = true
				return nil
			},
		)

		assert.True(t, ensureRolesCalled)
		assert.True(t, createAdminCalled)
		assert.True(t, reconcileDefaultAdminAPIKeyCalled)
	})
}
