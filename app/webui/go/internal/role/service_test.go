package role_test

import (
	"encoding/hex"
	"path/filepath"
	"slices"
	"testing"
	"time"

	"github.com/go-openapi/testify/v2/require"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	roleInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/role"
	sessionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/session"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
)

type testEnvironmentRow struct {
	database.BaseModel
	AccessToken *string `gorm:"column:access_token"`
	Name        string
	ApiUrl      string `gorm:"column:api_url"`
	Status      string
	Enabled     bool
}

func TestBackfillLegacyRoleAssignments(t *testing.T) {
	ctx := t.Context()

	t.Run("no-op without legacy column", func(t *testing.T) {
		db, roleSvc := setupUserAndRoleServices(t)
		require.False(t, db.Migrator().HasColumn("users", "roles"))
		require.NoError(t, roleSvc.BackfillLegacyRoleAssignments(ctx))
		require.NoError(t, roleSvc.BackfillLegacyRoleAssignments(ctx))
	})

	t.Run("converts legacy roles once", func(t *testing.T) {
		db, err := database.Initialize(ctx, "file:"+filepath.Join(t.TempDir(), "webui.db"))
		require.NoError(t, err)
		t.Cleanup(func() { require.NoError(t, db.Close()) })
		require.True(t, db.Migrator().HasColumn("users", "roles"))
		roleSvc := roleInternal.NewRoleService(db)
		t.Cleanup(roleSvc.Stop)
		require.NoError(t, roleSvc.EnsureBuiltInRoles(ctx))
		require.NoError(t, db.Exec("INSERT INTO environments (id, name, api_url) VALUES (?, ?, ?)", "env-1", "env-1", "http://env-1").Error)

		for id, roles := range map[string]string{
			"seed-admin":    `[]`,
			"legacy-admin":  `["user", " ADMIN "]`,
			"legacy-user":   `["user"]`,
			"legacy-empty":  `[]`,
			"legacy-null":   `null`,
			"legacy-blank":  `[" "]`,
			"legacy-broken": `not json`,
			"scoped-manual": `["admin"]`,
			"global-oidc":   `["admin"]`,
		} {
			require.NoError(t, db.Exec("INSERT INTO users (id, username, password_hash, roles) VALUES (?, ?, ?, ?)", id, id, "unused", roles).Error)
		}
		require.NoError(t, db.Create(&roleInternal.UserRoleAssignment{UserID: "seed-admin", RoleID: authz.BuiltInRoleAdmin, Source: roleInternal.RoleAssignmentSourceManual}).Error)
		envID := "env-1"
		require.NoError(t, roleSvc.ReplaceUserAssignments(
			ctx,
			"scoped-manual",
			roleInternal.RoleAssignmentSourceManual,
			[]roleInternal.UserRoleAssignment{{RoleID: authz.BuiltInRoleViewer, EnvironmentID: &envID}},
		))
		require.NoError(t, roleSvc.ReplaceUserAssignments(ctx, "global-oidc", "oidc", []roleInternal.UserRoleAssignment{{RoleID: authz.BuiltInRoleViewer}}))

		require.NoError(t, roleSvc.BackfillLegacyRoleAssignments(ctx))
		require.Equal(t, []string{authz.BuiltInRoleAdmin}, assignedRoleIDs(t, roleSvc, "legacy-admin"))
		for _, id := range []string{"legacy-user", "legacy-empty", "legacy-null", "legacy-blank", "legacy-broken"} {
			require.Equal(t, []string{authz.BuiltInRoleViewer}, assignedRoleIDs(t, roleSvc, id), id)
		}
		scoped, err := roleSvc.ListUserAssignments(ctx, "scoped-manual")
		require.NoError(t, err)
		require.Len(t, scoped, 1)
		require.Equal(t, &envID, scoped[0].EnvironmentID)
		oidc, err := roleSvc.ListUserAssignments(ctx, "global-oidc")
		require.NoError(t, err)
		require.Len(t, oidc, 1)
		require.Equal(t, "oidc", oidc[0].Source)
		ps, err := roleSvc.ResolveUserPermissionsInDB(ctx, db.DB, "scoped-manual")
		require.NoError(t, err)
		require.True(t, ps.Allows(authz.PermContainersList, "env-1"))
		require.False(t, ps.Allows(authz.PermContainersList, ""))

		require.NoError(t, roleSvc.ReplaceUserAssignments(ctx, "legacy-user", roleInternal.RoleAssignmentSourceManual, nil))
		require.NoError(t, db.Exec("INSERT INTO users (id, username, password_hash, roles) VALUES (?, ?, ?, ?)", "later-admin", "later-admin", "unused", `["admin"]`).Error)
		secondRoleSvc := roleInternal.NewRoleService(db)
		t.Cleanup(secondRoleSvc.Stop)
		require.NoError(t, secondRoleSvc.BackfillLegacyRoleAssignments(ctx))
		require.Empty(t, assignedRoleIDs(t, roleSvc, "legacy-user"))
		require.Empty(t, assignedRoleIDs(t, roleSvc, "later-admin"))
	})
}

func assignedRoleIDs(t *testing.T, roleSvc *roleInternal.RoleService, userID string) []string {
	t.Helper()
	assignments, err := roleSvc.ListUserAssignments(t.Context(), userID)
	require.NoError(t, err)
	ids := make([]string, 0, len(assignments))
	for _, a := range assignments {
		ids = append(ids, a.RoleID)
	}
	return ids
}

func TestEnsureBuiltInRolesSeedsAndRefreshesVariablePermissions(t *testing.T) {
	ctx := t.Context()
	db, roleSvc := setupUserAndRoleServices(t)

	oldEditorPermissions := slices.DeleteFunc(authz.BuiltInEditorPermissions(), func(permission string) bool {
		return slices.Contains([]string{
			authz.PermVariablesList,
			authz.PermVariablesRead,
			authz.PermVariablesCreate,
			authz.PermVariablesUpdate,
			authz.PermVariablesDelete,
			authz.PermVariablesSync,
		}, permission)
	})
	require.NoError(t, db.WithContext(ctx).Model(&roleInternal.Role{}).
		Where("id = ?", authz.BuiltInRoleEditor).
		Update("permissions", database.StringSlice(oldEditorPermissions)).Error)

	require.NoError(t, roleSvc.EnsureBuiltInRoles(ctx))

	loadRole := func(id string) roleInternal.Role {
		t.Helper()
		var r roleInternal.Role
		require.NoError(t, db.WithContext(ctx).Where("id = ?", id).First(&r).Error)
		return r
	}

	allVariablePermissions := []string{
		authz.PermVariablesList,
		authz.PermVariablesRead,
		authz.PermVariablesCreate,
		authz.PermVariablesUpdate,
		authz.PermVariablesDelete,
		authz.PermVariablesSync,
	}
	for _, roleID := range []string{authz.BuiltInRoleAdmin, authz.BuiltInRoleEditor, authz.BuiltInRoleNoShellEditor} {
		builtIn := loadRole(roleID)
		for _, permission := range allVariablePermissions {
			require.Contains(t, []string(builtIn.Permissions), permission, "role %s", roleID)
		}
	}
	for _, roleID := range []string{authz.BuiltInRoleViewer, authz.BuiltInRoleDeployer} {
		builtIn := loadRole(roleID)
		require.Contains(t, []string(builtIn.Permissions), authz.PermVariablesList)
		require.Contains(t, []string(builtIn.Permissions), authz.PermVariablesRead)
		for _, permission := range allVariablePermissions[2:] {
			require.NotContains(t, []string(builtIn.Permissions), permission, "role %s", roleID)
		}
	}
	monitor := loadRole(authz.BuiltInRoleMonitor)
	for _, permission := range allVariablePermissions {
		require.NotContains(t, []string(monitor.Permissions), permission)
	}
}

func TestSetUserAssignmentsRejectsUnknownRoleAndEnvironment(t *testing.T) {
	ctx := t.Context()
	db, roleSvc := setupUserAndRoleServices(t)
	victim := createTestUser(t, db, "victim", "victim")

	err := roleSvc.ReplaceUserAssignments(ctx, victim.ID, roleInternal.RoleAssignmentSourceManual, []roleInternal.UserRoleAssignment{
		{RoleID: "role_does_not_exist"},
	})
	require.Error(t, err)
	require.ErrorIs(t, err, common.ErrInvalidRoleAssignment)

	missingEnv := "env_does_not_exist"
	err = roleSvc.ReplaceUserAssignments(ctx, victim.ID, roleInternal.RoleAssignmentSourceManual, []roleInternal.UserRoleAssignment{
		{RoleID: authz.BuiltInRoleViewer, EnvironmentID: &missingEnv},
	})
	require.Error(t, err)
	require.ErrorIs(t, err, common.ErrInvalidRoleAssignment)
}

func TestEffectiveGlobalAdminCountEnforcesGuardAndIgnoresEnvScopedAndServiceAccounts(t *testing.T) {
	ctx := t.Context()
	db, roleSvc := setupUserAndRoleServices(t)
	envID := "env-1"
	createTestEnvironment(t, db, envID, "http://localhost:3552", nil)

	globalAdmin := createTestUser(t, db, "global-admin", "global-admin")
	envScopedAdmin := createTestUser(t, db, "env-scoped-admin", "env-scoped-admin")
	serviceAdmin := &userInternal.User{
		ID:               "service-admin",
		Username:         "service-admin",
		IsServiceAccount: true,
	}
	require.NoError(t, db.WithContext(ctx).Create(serviceAdmin).Error)

	require.NoError(t, roleSvc.ReplaceUserAssignments(ctx, globalAdmin.ID, roleInternal.RoleAssignmentSourceManual, []roleInternal.UserRoleAssignment{
		{RoleID: authz.BuiltInRoleAdmin, EnvironmentID: nil},
	}))
	require.NoError(t, roleSvc.ReplaceUserAssignments(ctx, envScopedAdmin.ID, roleInternal.RoleAssignmentSourceManual, []roleInternal.UserRoleAssignment{
		{RoleID: authz.BuiltInRoleAdmin, EnvironmentID: &envID},
	}))
	require.NoError(t, roleSvc.ReplaceUserAssignments(ctx, serviceAdmin.ID, roleInternal.RoleAssignmentSourceManual, []roleInternal.UserRoleAssignment{
		{RoleID: authz.BuiltInRoleAdmin, EnvironmentID: nil},
	}))

	count, err := roleSvc.CountGlobalAdmins(ctx, db.DB, "")
	require.NoError(t, err)
	require.Equal(t, 1, count)
	require.NoError(t, roleSvc.AssertGlobalAdminExists(ctx, db.DB))

	err = roleSvc.ReplaceUserAssignments(ctx, globalAdmin.ID, roleInternal.RoleAssignmentSourceManual, nil)
	require.Error(t, err)
	require.ErrorIs(t, err, common.ErrNoGlobalAdminRemains)
}

func TestResolveExecutionPermissions(t *testing.T) {
	t.Run("resolves current user permissions directly from DB", func(t *testing.T) {
		db, service := setupUserAndRoleServices(t)
		owner := createTestUser(t, db, "owner", "owner")
		grantGlobalAdmin(t, service, owner.ID)

		permissions, err := service.ResolveExecutionPermissions(t.Context(), owner.ID)
		require.NoError(t, err)
		require.True(t, permissions.Allows(authz.PermJobsRun, "0"))
		require.True(t, permissions.IsGlobalAdmin())

		require.NoError(t, db.Where("user_id = ?", owner.ID).Delete(&roleInternal.UserRoleAssignment{}).Error)
		permissions, err = service.ResolveExecutionPermissions(t.Context(), owner.ID)
		require.NoError(t, err)
		require.False(t, permissions.Allows(authz.PermJobsRun, "0"))
	})

	t.Run("rejects empty or deleted user", func(t *testing.T) {
		db, service := setupUserAndRoleServices(t)
		_, err := service.ResolveExecutionPermissions(t.Context(), "")
		require.Error(t, err)

		owner := createTestUser(t, db, "owner", "owner")
		require.NoError(t, db.Delete(owner).Error)
		_, err = service.ResolveExecutionPermissions(t.Context(), owner.ID)
		require.Error(t, err)
	})
}

func TestPermissionsManifestExposesTransitiveRequirements(t *testing.T) {
	requires := make(map[string][]string)
	descriptions := make(map[string]string)
	for _, resource := range roleInternal.BuildPermissionsManifest().Resources {
		require.NotEmpty(t, resource.Description, "resource %s", resource.Key)
		for _, action := range resource.Actions {
			requires[action.Permission] = action.Requires
			descriptions[action.Permission] = action.Description
		}
	}
	require.ElementsMatch(t, []string{authz.PermImagesList, authz.PermImagesRead, authz.PermVulnsList, authz.PermActivitiesList, authz.PermActivitiesRead}, requires[authz.PermImagesPatch])
	require.Empty(t, requires[authz.PermContainersList])
	require.NotEmpty(t, descriptions[authz.PermContainersList])
}

func TestPermissionsManifestETagIsStableHex(t *testing.T) {
	etag := roleInternal.PermissionsManifestETag()
	decoded, err := hex.DecodeString(etag)
	require.NoError(t, err)
	require.Len(t, decoded, 8)
	require.Equal(t, etag, roleInternal.PermissionsManifestETag())
}

func setupAuthServiceTestDB(t *testing.T) *database.DB {
	t.Helper()
	db, err := gorm.Open(sqlite.Open(":memory:"), &gorm.Config{})
	require.NoError(t, err)
	require.NoError(t, db.AutoMigrate(
		&settingsInternal.SettingVariable{},
		&userInternal.User{},
		&sessionInternal.UserSession{},
		&testEnvironmentRow{},
		&roleInternal.Role{},
		&roleInternal.UserRoleAssignment{},
	))
	return &database.DB{DB: db}
}

func setupUserAndRoleServices(t *testing.T) (*database.DB, *roleInternal.RoleService) {
	t.Helper()
	db := setupAuthServiceTestDB(t)
	roleService := roleInternal.NewRoleService(db)
	t.Cleanup(roleService.Stop)
	require.NoError(t, roleService.EnsureBuiltInRoles(t.Context()))
	return db, roleService
}

func createTestUser(t *testing.T, db *database.DB, id, username string) *userInternal.User {
	t.Helper()
	created := &userInternal.User{ID: id, Username: username}
	require.NoError(t, db.WithContext(t.Context()).Create(created).Error)
	return created
}

func grantGlobalAdmin(t *testing.T, roleService *roleInternal.RoleService, userID string) {
	t.Helper()
	require.NoError(t, roleService.ReplaceUserAssignments(t.Context(), userID, roleInternal.RoleAssignmentSourceManual, []roleInternal.UserRoleAssignment{
		{RoleID: authz.BuiltInRoleAdmin},
	}))
}

func createTestEnvironment(t *testing.T, db *database.DB, id, apiURL string, accessToken *string) {
	t.Helper()
	now := time.Now()
	require.NoError(t, db.WithContext(t.Context()).Create(&testEnvironmentRow{
		ID: id, CreatedAt: now, UpdatedAt: &now,
		Name:        "env-" + id,
		ApiUrl:      apiURL,
		Status:      "online",
		Enabled:     true,
		AccessToken: accessToken,
	}).Error)
}

func (testEnvironmentRow) TableName() string { return "environments" }
