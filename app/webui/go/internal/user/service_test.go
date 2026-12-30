package user_test

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/go-openapi/testify/v2/require"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"

	kit "kit.getarcane.app"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	roleInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/role"
	sessionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/session"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

func setupAuthServiceTestDB(t *testing.T) *database.DB {
	t.Helper()
	db, err := gorm.Open(sqlite.Open(":memory:"), &gorm.Config{})
	require.NoError(t, err)
	require.NoError(t, db.AutoMigrate(
		&settingsInternal.SettingVariable{},
		&userInternal.User{},
		&userInternal.UserBackdrop{},
		&sessionInternal.UserSession{},
		&roleInternal.Role{},
		&roleInternal.UserRoleAssignment{},
	))
	require.NoError(t, db.Exec("CREATE UNIQUE INDEX idx_users_username_unique ON users(username)").Error)
	require.NoError(
		t,
		db.Exec("CREATE TABLE IF NOT EXISTS environments (id text PRIMARY KEY, created_at datetime, updated_at dateti"+
			"me, name text, api_url text, status text, enabled numeric, hidden numeric, last_see"+
			"n datetime, last_agent_transport text, access_token text, parent_environment_id text"+
			")").Error,
	)
	testDB := &database.DB{DB: db}
	t.Cleanup(func() { require.NoError(t, testDB.Close()) })
	return testDB
}

func setupUserAndRoleServices(t *testing.T) (*database.DB, *userInternal.UserService, *roleInternal.RoleService) {
	t.Helper()
	db := setupAuthServiceTestDB(t)
	localRole := roleInternal.NewRoleService(db)
	t.Cleanup(localRole.Stop)
	require.NoError(t, localRole.EnsureBuiltInRoles(t.Context()))
	userRecord := userInternal.NewUserService(userInternal.UserServiceParams{
		DB:          db,
		RoleService: localRole,
	})
	t.Cleanup(userRecord.Stop)
	return db, userRecord, localRole
}

func createTestUser(t *testing.T, db *database.DB, id, username string) *userInternal.User {
	t.Helper()
	created := &userInternal.User{
		BaseModel: database.BaseModel{ID: id},
		Username:  username,
	}
	require.NoError(t, db.WithContext(t.Context()).Create(created).Error)
	return created
}

func grantGlobalAdmin(t *testing.T, roleSvc *roleInternal.RoleService, userID string) {
	t.Helper()
	require.NoError(t, roleSvc.ReplaceUserAssignments(t.Context(), userID, roleInternal.RoleAssignmentSourceManual, []roleInternal.UserRoleAssignment{
		{RoleID: authz.BuiltInRoleAdmin, EnvironmentID: nil},
	}))
}

func TestToUserResponseDtoSetsCanDeleteFromGlobalAdminCount(t *testing.T) {
	db, userSvc, roleSvc := setupUserAndRoleServices(t)
	ctx := t.Context()

	lastAdmin := createTestUser(t, db, "admin-1", "arcane")
	grantGlobalAdmin(t, roleSvc, lastAdmin.ID)
	nonAdmin := createTestUser(t, db, "user-1", "user")

	adminDTO, err := userSvc.ToUserResponseDto(ctx, *lastAdmin)
	require.NoError(t, err)
	require.False(t, adminDTO.CanDelete)
	userDTO, err := userSvc.ToUserResponseDto(ctx, *nonAdmin)
	require.NoError(t, err)
	require.True(t, userDTO.CanDelete)

	backup := createTestUser(t, db, "admin-2", "backup")
	grantGlobalAdmin(t, roleSvc, backup.ID)
	adminDTO, err = userSvc.ToUserResponseDto(ctx, *lastAdmin)
	require.NoError(t, err)
	require.True(t, adminDTO.CanDelete)
}

func TestUpdateProfilePersistsFieldsFontsAndTimeFormat(t *testing.T) {
	db, userSvc, _ := setupUserAndRoleServices(t)
	ctx := t.Context()

	u := createTestUser(t, db, "user-1", "fontuser")
	require.Nil(t, u.FontSize)
	require.Equal(t, types.TimeFormatAuto, u.TimeFormat)

	_, err := userSvc.UpdateProfile(ctx, u.ID, userInternal.ProfileUpdate{
		DisplayName:       new("  Andre\u0301  "),
		UpdateDisplayName: true,
		FontSize:          new(16),
		UpdateFontSize:    true,
		TimeFormat:        types.TimeFormat24Hour,
		UpdateTimeFormat:  true,
		Preferences: &types.UserPreferences{
			InterfaceFont: new("'Inter', 微软雅黑"),
			MonospaceFont: new("JetBrains Mono"),
			CodeFont:      new(`"Fira Code"`),
		},
	})
	require.NoError(t, err)

	reloaded, err := userSvc.GetUserByID(ctx, u.ID)
	require.NoError(t, err)
	require.Equal(t, "André", kit.FromPtr(reloaded.DisplayName))
	require.Equal(t, 16, kit.FromPtr(reloaded.FontSize))
	require.Equal(t, types.TimeFormat24Hour, reloaded.TimeFormat)
	require.Equal(t, "'Inter', 微软雅黑", kit.FromPtr(reloaded.Preferences.InterfaceFont))
	require.Equal(t, "JetBrains Mono", kit.FromPtr(reloaded.Preferences.MonospaceFont))
	require.Equal(t, `"Fira Code"`, kit.FromPtr(reloaded.Preferences.CodeFont))

	dto, err := userSvc.ToUserResponseDto(ctx, *reloaded)
	require.NoError(t, err)
	require.Equal(t, 16, kit.FromPtr(dto.FontSize))
	require.Equal(t, types.TimeFormat24Hour, dto.TimeFormat)
	require.Equal(t, "'Inter', 微软雅黑", kit.FromPtr(dto.Preferences.InterfaceFont))
}

func TestUpdateProfileNormalizesDashboardLayout(t *testing.T) {
	db, userSvc, _ := setupUserAndRoleServices(t)
	ctx := t.Context()

	tooManyWidgets := make([]types.DashboardWidgetLayout, 0, 55)
	cappedWidgets := make([]types.DashboardWidgetLayout, 0, 50)
	for i := range 55 {
		tooManyWidgets = append(tooManyWidgets, types.DashboardWidgetLayout{
			ID:   fmt.Sprintf("query-%d", i),
			Type: "resourceQuery",
		})
		if i < 50 {
			cappedWidgets = append(cappedWidgets, types.DashboardWidgetLayout{
				ID:   fmt.Sprintf("query-%d", i),
				Type: "resourceQuery",
				W:    2,
				H:    2,
			})
		}
	}
	manyFilters := make(map[string]string, 25)
	for i := range 25 {
		manyFilters[fmt.Sprintf("key-%02d", i)] = "value"
	}
	cappedFilters := make(map[string]string, 20)
	for i := range 20 {
		cappedFilters[fmt.Sprintf("key-%02d", i)] = "value"
	}

	tests := []struct {
		name         string
		layout       []types.DashboardWidgetLayout
		want         []types.DashboardWidgetLayout
		generatedIDs []int
	}{
		{
			name: "legacy built-ins resolve type from id and clamp",
			layout: []types.DashboardWidgetLayout{
				{ID: "attention", X: 10, Y: -2, W: 20, H: 30},
				{ID: "unknown", W: 6, H: 4},
				{ID: "healthy", X: 11, W: 1, H: 1},
				{ID: "attention", W: 4, H: 4},
				{ID: "jobs"},
				{ID: "memory", X: 2, Y: 3, W: 5, H: 6, Hidden: true},
			},
			want: []types.DashboardWidgetLayout{
				{ID: "attention", Type: "attention", W: 12, H: 12},
				{ID: "healthy", Type: "healthy", X: 10, W: 2, H: 2},
				{ID: "jobs", Type: "jobs", W: 3, H: 3},
				{ID: "memory", Type: "memory", X: 2, Y: 3, W: 5, H: 6, Hidden: true},
			},
		},
		{
			name: "multi widgets without id get unique ids",
			layout: []types.DashboardWidgetLayout{
				{Type: "resourceQuery", W: 4, H: 3},
				{Type: "containerStats"},
				{Type: "healthy"},
				{ID: "q1", Type: "resourceQuery", W: 4, H: 3},
			},
			want: []types.DashboardWidgetLayout{
				{Type: "resourceQuery", W: 4, H: 3},
				{Type: "containerStats", W: 4, H: 5},
				{ID: "q1", Type: "resourceQuery", W: 4, H: 3},
			},
			generatedIDs: []int{0, 1},
		},
		{
			name: "title capped at 80 runes",
			layout: []types.DashboardWidgetLayout{
				{ID: "q1", Type: "resourceQuery", Title: strings.Repeat("é", 90)},
			},
			want: []types.DashboardWidgetLayout{
				{ID: "q1", Type: "resourceQuery", Title: strings.Repeat("é", 80), W: 2, H: 2},
			},
		},
		{
			name:   "layout capped at 50 widgets",
			layout: tooManyWidgets,
			want:   cappedWidgets,
		},
		{
			name: "config sanitized on multi types and dropped on built-ins",
			layout: []types.DashboardWidgetLayout{
				{
					ID:   "q1",
					Type: "resourceQuery",
					Config: &types.DashboardWidgetConfig{
						EnvironmentIDs: []string{"0", "", "env-1", "0"},
						ResourceKind:   "pods",
						Search:         strings.Repeat("s", 300),
						Filters:        manyFilters,
						Display:        "grid",
						Limit:          500,
					},
				},
				{
					ID:     "healthy",
					Config: &types.DashboardWidgetConfig{ResourceKind: "containers"},
				},
			},
			want: []types.DashboardWidgetLayout{
				{
					ID:   "q1",
					Type: "resourceQuery",
					W:    2,
					H:    2,
					Config: &types.DashboardWidgetConfig{
						EnvironmentIDs: []string{"0", "env-1"},
						Search:         strings.Repeat("s", 256),
						Filters:        cappedFilters,
						Display:        "count",
						Limit:          50,
					},
				},
				{ID: "healthy", Type: "healthy", W: 2, H: 2},
			},
		},
	}

	for i, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			u := createTestUser(t, db, fmt.Sprintf("user-%d", i), fmt.Sprintf("dashboard-layout-user-%d", i))
			_, err := userSvc.UpdateProfile(ctx, u.ID, userInternal.ProfileUpdate{
				Preferences: &types.UserPreferences{DashboardLayout: &tt.layout},
			})
			require.NoError(t, err)

			reloaded, err := userSvc.GetUserByID(ctx, u.ID)
			require.NoError(t, err)
			got := slices.Clone(*reloaded.Preferences.DashboardLayout)
			ids := make([]string, 0, len(tt.generatedIDs))
			for _, idx := range tt.generatedIDs {
				require.NotEmpty(t, got[idx].ID)
				ids = append(ids, got[idx].ID)
				got[idx].ID = ""
			}
			require.Len(t, slices.Compact(slices.Sorted(slices.Values(ids))), len(ids))
			require.Equal(t, tt.want, got)
		})
	}
}

func themePalette(color string) types.ThemePalette {
	return types.ThemePalette{
		Background:               color,
		Foreground:               color,
		Card:                     color,
		CardForeground:           color,
		Popover:                  color,
		PopoverForeground:        color,
		Primary:                  color,
		PrimaryForeground:        color,
		Secondary:                color,
		SecondaryForeground:      color,
		Muted:                    color,
		MutedForeground:          color,
		Accent:                   color,
		AccentForeground:         color,
		Border:                   color,
		Input:                    color,
		Ring:                     color,
		Sidebar:                  color,
		SidebarForeground:        color,
		SidebarPrimary:           color,
		SidebarPrimaryForeground: color,
		SidebarAccent:            color,
		SidebarAccentForeground:  color,
		SidebarBorder:            color,
		SidebarRing:              color,
		Surface:                  color,
		GlassShadowColor:         color,
		SyntaxComment:            color,
		SyntaxKeyword:            color,
		SyntaxProperty:           color,
		SyntaxString:             color,
		SyntaxNumber:             color,
		SyntaxOperator:           color,
	}
}

func customTheme(id string, dark types.ThemePalette) types.CustomTheme {
	return types.CustomTheme{
		ID:    id,
		Name:  "My Theme",
		Light: themePalette("#ffffff"),
		Dark:  dark,
	}
}

func TestUpdateProfileValidatesCustomThemes(t *testing.T) {
	db, userSvc, _ := setupUserAndRoleServices(t)
	ctx := t.Context()

	u := createTestUser(t, db, "user-1", "custom-theme-user")
	themes := []types.CustomTheme{customTheme("custom-midnight", themePalette("oklch(0.2 0.05 260)"))}
	_, err := userSvc.UpdateProfile(ctx, u.ID, userInternal.ProfileUpdate{
		Preferences: &types.UserPreferences{CustomThemes: &themes},
	})
	require.NoError(t, err)

	reloaded, err := userSvc.GetUserByID(ctx, u.ID)
	require.NoError(t, err)
	require.Equal(t, &themes, reloaded.Preferences.CustomThemes)

	tooMany := make([]types.CustomTheme, 0, 21)
	for i := range 21 {
		tooMany = append(tooMany, customTheme(fmt.Sprintf("custom-theme-%d", i), themePalette("#000000")))
	}
	tests := []struct {
		name    string
		wantMsg string
		themes  []types.CustomTheme
	}{
		{
			name:    "css injection",
			themes:  []types.CustomTheme{customTheme("custom-evil", themePalette("red; } body {"))},
			wantMsg: `custom theme "custom-evil": dark token "background" is not a valid color`,
		},
		{
			name:    "missing prefix",
			themes:  []types.CustomTheme{customTheme("midnight", themePalette("#000000"))},
			wantMsg: `custom theme "midnight": id must start with custom-`,
		},
		{
			name: "duplicate ids",
			themes: []types.CustomTheme{
				customTheme("custom-midnight", themePalette("#000000")),
				customTheme("custom-midnight", themePalette("#111111")),
			},
			wantMsg: `custom theme "custom-midnight": id is used more than once`,
		},
		{
			name:    "too many themes",
			themes:  tooMany,
			wantMsg: "at most 20 custom themes are allowed",
		},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			_, updateErr := userSvc.UpdateProfile(ctx, u.ID, userInternal.ProfileUpdate{
				Preferences: &types.UserPreferences{CustomThemes: &tt.themes},
			})
			require.ErrorIs(t, updateErr, common.ErrValidation)
			require.ErrorContains(t, updateErr, tt.wantMsg)
		})
	}
}

func TestCreateDefaultAdminDoesNotPromoteRenamedArcaneUser(t *testing.T) {
	db, userSvc, roleSvc := setupUserAndRoleServices(t)
	ctx := t.Context()

	admin := createTestUser(t, db, "admin-1", "boss")
	grantGlobalAdmin(t, roleSvc, admin.ID)
	imposter := createTestUser(t, db, "user-2", "arcane")

	require.NoError(t, userSvc.CreateDefaultAdmin(ctx, userInternal.DefaultAdminOptions{Username: "arcane"}))

	assignments, err := roleSvc.ListUserAssignments(ctx, imposter.ID)
	require.NoError(t, err)
	require.Empty(t, assignments)
}

func TestCreateDefaultAdminRecoversArcaneUserWhenNoGlobalAdminExists(t *testing.T) {
	db, userSvc, roleSvc := setupUserAndRoleServices(t)
	ctx := t.Context()

	orphan := createTestUser(t, db, "user-1", "arcane")

	require.NoError(t, userSvc.CreateDefaultAdmin(ctx, userInternal.DefaultAdminOptions{Username: "arcane"}))

	assignments, err := roleSvc.ListUserAssignments(ctx, orphan.ID)
	require.NoError(t, err)
	require.Len(t, assignments, 1)
	require.Equal(t, authz.BuiltInRoleAdmin, assignments[0].RoleID)
	require.Nil(t, assignments[0].EnvironmentID)
}

func TestCreateDefaultAdminUsesConfiguredCredentials(t *testing.T) {
	_, userSvc, roleSvc := setupUserAndRoleServices(t)
	ctx := t.Context()

	require.NoError(t, userSvc.CreateDefaultAdmin(ctx, userInternal.DefaultAdminOptions{
		Username: "ops-admin",
		Password: "Sup3r-Secret-Pass!",
	}))

	admin, err := userSvc.GetUserByUsername(ctx, "ops-admin")
	require.NoError(t, err)
	require.False(t, admin.RequiresPasswordChange)
	require.NoError(t, userSvc.ValidatePassword(ctx, admin.PasswordHash, "Sup3r-Secret-Pass!"))

	perms, err := roleSvc.ResolvePermissions(ctx, admin.ID)
	require.NoError(t, err)
	require.True(t, perms.IsGlobalAdmin())
}

func TestCreateDefaultAdminGeneratesRandomPasswordWhenUnset(t *testing.T) {
	_, userSvc, _ := setupUserAndRoleServices(t)
	ctx := t.Context()

	dataDirectory := filepath.Join(t.TempDir(), "data")

	require.NoError(t, userSvc.CreateDefaultAdmin(ctx, userInternal.DefaultAdminOptions{
		Username:      "arcane",
		DataDirectory: dataDirectory,
	}))

	admin, err := userSvc.GetUserByUsername(ctx, "arcane")
	require.NoError(t, err)
	require.True(t, admin.RequiresPasswordChange)
	require.Error(t, userSvc.ValidatePassword(ctx, admin.PasswordHash, "arcane-admin"))

	generated, err := os.ReadFile(filepath.Join(dataDirectory, userInternal.InitialAdminPasswordFile))
	require.NoError(t, err)
	require.NoError(t, userSvc.ValidatePassword(ctx, admin.PasswordHash, strings.TrimSpace(string(generated))))
}

func TestBackdropUploadReplaceAndDelete(t *testing.T) {
	db, userSvc, _ := setupUserAndRoleServices(t)
	ctx := t.Context()
	createTestUser(t, db, "u-backdrop", "backdrop")

	backdropURL := func() string {
		u, err := userSvc.GetUser(ctx, "u-backdrop")
		require.NoError(t, err)
		dto, err := userSvc.ToUserResponseDto(ctx, *u)
		require.NoError(t, err)
		return kit.FromPtr(dto.BackdropURL)
	}
	require.Empty(t, backdropURL())

	png := append([]byte("\x89PNG\r\n\x1a\n"), "first"...)
	require.NoError(t, userSvc.UploadBackdrop(ctx, "u-backdrop", bytes.NewReader(png)))
	data, mimeType, err := userSvc.GetBackdrop(ctx, "u-backdrop")
	require.NoError(t, err)
	require.Equal(t, png, data)
	require.Equal(t, "image/png", mimeType)
	firstURL := backdropURL()
	require.True(t, strings.HasPrefix(firstURL, "/api/auth/me/backdrop?v="))

	jpeg := append([]byte("\xff\xd8\xff"), "second"...)
	require.NoError(t, userSvc.UploadBackdrop(ctx, "u-backdrop", bytes.NewReader(jpeg)))
	_, mimeType, err = userSvc.GetBackdrop(ctx, "u-backdrop")
	require.NoError(t, err)
	require.Equal(t, "image/jpeg", mimeType)
	require.NotEqual(t, firstURL, backdropURL(), "a new upload changes the cache-busting URL")

	require.NoError(t, userSvc.DeleteBackdrop(ctx, "u-backdrop"))
	_, _, err = userSvc.GetBackdrop(ctx, "u-backdrop")
	require.ErrorIs(t, err, common.ErrNotFound)
	require.Empty(t, backdropURL())
}

func TestBackdropUploadRejectsInvalidImages(t *testing.T) {
	db, userSvc, _ := setupUserAndRoleServices(t)
	ctx := t.Context()
	createTestUser(t, db, "u-invalid", "invalid")

	err := userSvc.UploadBackdrop(ctx, "u-invalid", strings.NewReader("<svg></svg>"))
	require.ErrorIs(t, err, userInternal.ErrBackdropUnsupported)

	oversized := append([]byte("\x89PNG\r\n\x1a\n"), make([]byte, userInternal.BackdropMaxBytes)...)
	err = userSvc.UploadBackdrop(ctx, "u-invalid", bytes.NewReader(oversized))
	require.ErrorIs(t, err, userInternal.ErrBackdropTooLarge)

	_, _, err = userSvc.GetBackdrop(ctx, "u-invalid")
	require.ErrorIs(t, err, common.ErrNotFound)
}

func TestUpdateProfileMergesTableAndSplitPreferencesAndInvalidatesCache(t *testing.T) {
	db, userSvc, _ := setupUserAndRoleServices(t)
	ctx := t.Context()
	u := createTestUser(t, db, "prefs-user-1", "alice")

	// Prime the cache before updating.
	cached, err := userSvc.GetUser(ctx, u.ID)
	require.NoError(t, err)
	require.Nil(t, cached.Preferences.TablePreferences)

	_, err = userSvc.UpdateProfile(ctx, u.ID, userInternal.ProfileUpdate{
		Preferences: &types.UserPreferences{
			TablePreferences: new(map[string]types.TablePreferences{
				"containers": {Limit: new(25)},
			}),
			SplitPaneSizes: new(map[string]int{
				"pane-a": 240,
			}),
		},
	})
	require.NoError(t, err)

	// A second update sends only its changed entry; existing entries must survive.
	_, err = userSvc.UpdateProfile(ctx, u.ID, userInternal.ProfileUpdate{
		Preferences: &types.UserPreferences{
			TablePreferences: new(map[string]types.TablePreferences{
				"images": {Limit: new(50)},
			}),
			SplitPaneSizes: new(map[string]int{
				"pane-b": 360,
			}),
		},
	})
	require.NoError(t, err)

	reloaded, err := userSvc.GetUser(ctx, u.ID)
	require.NoError(t, err)
	require.Equal(t, map[string]types.TablePreferences{
		"containers": {Limit: new(25)},
		"images":     {Limit: new(50)},
	}, kit.FromPtr(reloaded.Preferences.TablePreferences))
	require.Equal(t, map[string]int{
		"pane-a": 240,
		"pane-b": 360,
	}, kit.FromPtr(reloaded.Preferences.SplitPaneSizes))
}

func TestUpdateProfileEnforcesTablePreferencesByteCap(t *testing.T) {
	db, userSvc, _ := setupUserAndRoleServices(t)
	ctx := t.Context()
	u := createTestUser(t, db, "prefs-stuck-user", "bob")

	chunk := strings.Repeat("a", 150<<10)
	_, err := userSvc.UpdateProfile(ctx, u.ID, userInternal.ProfileUpdate{
		Preferences: &types.UserPreferences{
			TablePreferences: new(map[string]types.TablePreferences{
				"arcane-container-table": {Search: chunk},
			}),
		},
	})
	require.NoError(t, err)

	_, err = userSvc.UpdateProfile(ctx, u.ID, userInternal.ProfileUpdate{
		Preferences: &types.UserPreferences{
			TablePreferences: new(map[string]types.TablePreferences{
				"arcane-image-table": {Filters: map[string]any{"query": chunk}},
			}),
		},
	})
	require.ErrorIs(t, err, common.ErrValidation)
	fieldErr, ok := errors.AsType[*types.FieldError](err)
	require.True(t, ok)
	require.Equal(t, "preferences", fieldErr.Field)

	afterReject, err := userSvc.GetUser(ctx, u.ID)
	require.NoError(t, err)
	require.NotContains(t, kit.FromPtr(afterReject.Preferences.TablePreferences), "arcane-image-table")
	require.Equal(t, chunk, kit.FromPtr(afterReject.Preferences.TablePreferences)["arcane-container-table"].Search)
}
