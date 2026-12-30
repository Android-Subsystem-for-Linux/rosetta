package environment

import (
	"testing"
	"time"

	"github.com/go-openapi/testify/v2/require"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/pagination"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

func setupEnvironmentServiceTestDB(t *testing.T) *database.DB {
	t.Helper()
	db, err := gorm.Open(sqlite.Open(":memory:"), &gorm.Config{})
	require.NoError(t, err)
	require.NoError(t, db.AutoMigrate(&Environment{}))
	return &database.DB{DB: db}
}

func createTestEnvironment(t *testing.T, db *database.DB, id, name, apiURL string) {
	t.Helper()
	now := time.Now()
	require.NoError(t, db.WithContext(t.Context()).Create(&Environment{
		BaseModel: database.BaseModel{
			ID:        id,
			CreatedAt: now,
			UpdatedAt: &now,
		},
		Name:    name,
		ApiUrl:  apiURL,
		Status:  string(EnvironmentStatusOnline),
		Enabled: true,
	}).Error)
}

func TestLister_ListEnvironmentsPaginated_FiltersByAccessibleEnvIDs(t *testing.T) {
	ctx := t.Context()
	db := setupEnvironmentServiceTestDB(t)
	lister := NewLister(ListerParams{DB: db, Config: &config.Config{LocalDockerEnabled: true}})

	createTestEnvironment(t, db, "0", "Local", "http://127.0.0.1:0")
	createTestEnvironment(t, db, "other", "Other", "http://127.0.0.1:9999")

	params := pagination.QueryParams{Start: 0, Limit: 20}

	all, _, err := lister.ListEnvironmentsPaginated(ctx, params, nil)
	require.NoError(t, err)
	require.ElementsMatch(t, []string{"0", "other"}, environmentIDs(all))

	scoped, _, err := lister.ListEnvironmentsPaginated(ctx, params, []string{"0"})
	require.NoError(t, err)
	require.Equal(t, []string{"0"}, environmentIDs(scoped))

	none, _, err := lister.ListEnvironmentsPaginated(ctx, params, []string{})
	require.NoError(t, err)
	require.Empty(t, none)
}

func TestLister_ApplyRuntimeState_SetsLocalDockerEnabled(t *testing.T) {
	lister := NewLister(ListerParams{Config: &config.Config{LocalDockerEnabled: true}})
	applied := lister.ApplyRuntimeState(types.Environment{ID: LocalEnvironmentID, Name: "Local"})
	require.NotNil(t, applied.LocalDockerEnabled)
	require.True(t, *applied.LocalDockerEnabled)

	disabled := NewLister(ListerParams{Config: &config.Config{LocalDockerEnabled: false}})
	applied = disabled.ApplyRuntimeState(types.Environment{ID: LocalEnvironmentID, Name: "Local"})
	require.NotNil(t, applied.LocalDockerEnabled)
	require.False(t, *applied.LocalDockerEnabled)
}

func environmentIDs(environments []types.Environment) []string {
	ids := make([]string, 0, len(environments))
	for _, env := range environments {
		ids = append(ids, env.ID)
	}
	return ids
}
