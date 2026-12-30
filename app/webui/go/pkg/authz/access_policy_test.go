package authz_test

import (
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"

	"github.com/go-openapi/testify/v2/require"

	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
)

func TestAccessSurfaceRegistryDefinesSettingsCustomizeAndLandingSemantics(t *testing.T) {
	notifications := requireAccessSurface(t, "settings.category.notifications")
	require.Equal(t, "/settings/notifications", notifications.URL)
	require.Equal(t, authz.AccessScopeModeGlobalOnly, notifications.ScopeMode)
	require.ElementsMatch(t, []string{authz.PermNotificationsList, authz.PermNotificationsRead}, notifications.Permissions)

	s3Destinations := requireAccessSurface(t, "settings.category.s3destinations")
	require.Equal(t, "/settings/backups/s3", s3Destinations.URL)
	require.Equal(t, authz.AccessScopeModeGlobalOnly, s3Destinations.ScopeMode)
	require.ElementsMatch(t, []string{authz.PermS3DestinationsList, authz.PermS3DestinationsRead}, s3Destinations.Permissions)

	systemBackups := requireAccessSurface(t, "settings.category.systembackups")
	require.Equal(t, "/settings/backups", systemBackups.URL)

	diagnostics := requireAccessSurface(t, "settings.category.diagnostics")
	require.Equal(t, "/settings/diagnostics", diagnostics.URL)
	require.Equal(t, authz.AccessScopeModeGlobalOnly, diagnostics.ScopeMode)
	require.ElementsMatch(t, []string{authz.PermDiagnosticsRead}, diagnostics.Permissions)

	templates := requireAccessSurface(t, "route.projects.templates")
	require.Equal(t, authz.AccessSurfaceKindRoute, templates.Kind)
	require.Equal(t, authz.AccessScopeModeGlobalOnly, templates.ScopeMode)
	require.ElementsMatch(t, []string{authz.PermTemplatesList, authz.PermTemplatesRead}, templates.Permissions)
	require.Equal(t, 40, templates.FallbackOrder)

	variables := requireAccessSurface(t, "route.variables")
	require.Equal(t, authz.AccessSurfaceKindRoute, variables.Kind)
	require.Equal(t, authz.AccessScopeModeGlobalOnly, variables.ScopeMode)
	require.Equal(t, authz.AccessMatchModeAnyOf, variables.MatchMode)
	require.ElementsMatch(t, []string{authz.PermVariablesList, authz.PermVariablesRead, authz.PermVariablesProvidersList, authz.PermVariablesProvidersRead}, variables.Permissions)
	require.NotContains(t, variables.Permissions, authz.PermTemplatesRead)

	activities := requireAccessSurface(t, "route.activities")
	require.Equal(t, authz.AccessSurfaceKindRoute, activities.Kind)
	require.Empty(t, activities.URL)
	require.Equal(t, authz.AccessScopeModeAnyEffectiveScope, activities.ScopeMode)
	require.ElementsMatch(t, []string{authz.PermActivitiesList, authz.PermActivitiesRead}, activities.Permissions)

	settingsLanding := requireAccessSurface(t, "landing.settings")
	require.Equal(t, authz.AccessSurfaceKindLanding, settingsLanding.Kind)
	require.Equal(t, "/settings", settingsLanding.URL)
	require.Equal(t, authz.AccessModeAnyChild, settingsLanding.AccessMode)
	require.Contains(t, settingsLanding.Children, "settings.category.docker")
	require.Contains(t, settingsLanding.Children, "settings.category.notifications")
	require.Contains(t, settingsLanding.Children, "settings.category.systembackups")
	require.Contains(t, settingsLanding.Children, "settings.category.s3destinations")
	require.Contains(t, settingsLanding.Children, "settings.category.diagnostics")

	_, hasSystemLanding := findAccessSurface("landing.system")
	require.False(t, hasSystemLanding)
	for _, removed := range []string{
		"settings.category.apikeys",
		"settings.category.authentication",
		"settings.category.roles",
		"settings.category.groups",
		"settings.category.users",
		"settings.category.branding",
		"settings.category.connectivity",
		"route.settings.roles.new",
		"route.settings.roles.detail",
		"route.settings.groups.new",
		"route.settings.groups.detail",
	} {
		_, ok := findAccessSurface(removed)
		require.False(t, ok, "removed surface %s must not exist", removed)
	}
}

func TestCanAccessSurfaceEvaluatesScopeModesAndLandingChildren(t *testing.T) {
	notificationPS := authz.NewPermissionSet()
	notificationPS.AddEnv("env-a", authz.PermNotificationsList)
	require.False(t, authz.CanAccessSurface(notificationPS, "settings.category.notifications", "env-a"))
	require.False(t, authz.CanAccessSurface(notificationPS, "landing.settings", "env-a"))
	notificationPS.AddGlobal(authz.PermNotificationsList)
	require.True(t, authz.CanAccessSurface(notificationPS, "settings.category.notifications", "env-a"))
	require.True(t, authz.CanAccessSurface(notificationPS, "landing.settings", "env-a"))

	registryPS := authz.NewPermissionSet()
	registryPS.AddGlobal(authz.PermRegistriesRead)
	require.True(t, authz.CanAccessSurface(registryPS, "route.images.registries", "env-a"))
	require.Equal(t, 41, requireAccessSurface(t, "route.images.registries").FallbackOrder)
	require.False(t, authz.CanAccessSurface(registryPS, "route.projects.templates", "env-a"))

	variablePS := authz.NewPermissionSet()
	variablePS.AddGlobal(authz.PermVariablesList)
	require.True(t, authz.CanAccessSurface(variablePS, "route.variables", "env-a"))
	require.Equal(t, 42, requireAccessSurface(t, "route.variables").FallbackOrder)
	templatePS := authz.NewPermissionSet()
	templatePS.AddGlobal(authz.PermTemplatesRead)
	require.False(t, authz.CanAccessSurface(templatePS, "route.variables", "env-a"))

	activitiesPS := authz.NewPermissionSet()
	activitiesPS.AddEnv("env-a", authz.PermActivitiesList)
	require.True(t, authz.CanAccessSurface(activitiesPS, "route.activities", "env-b"))
	require.False(t, authz.CanAccessSurface(authz.NewPermissionSet(), "route.activities", "env-a"))

	nonAdminPS := authz.NewPermissionSet()
	nonAdminPS.AddGlobal(authz.BuiltInEditorPermissions()...)

	backupsPS := authz.NewPermissionSet()
	backupsPS.AddGlobal(authz.PermSystemBackupsList)
	require.True(t, authz.CanAccessSurface(backupsPS, "settings.category.systembackups", "env-a"))
	require.True(t, authz.CanAccessSurface(backupsPS, "landing.settings", "env-a"))
	require.False(t, authz.CanAccessSurface(nonAdminPS, "settings.category.systembackups", "env-a"))

	require.False(t, authz.CanAccessSurface(authz.NewPermissionSet(), "missing.surface", "env-a"))
}

func TestCanAccessSurfaceGatesSettingsCategoriesByScope(t *testing.T) {
	envSettingsPS := authz.NewPermissionSet()
	envSettingsPS.AddEnv("env-a", authz.PermEnvironmentSettingsRead)
	for _, category := range []string{"storage", "docker", "security", "timeouts", "activity", "metrics", "build"} {
		require.True(t, authz.CanAccessSurface(envSettingsPS, "settings.category."+category, "env-a"), category)
		require.False(t, authz.CanAccessSurface(envSettingsPS, "settings.category."+category, "env-b"), category)
	}
	require.True(t, authz.CanAccessSurface(envSettingsPS, "landing.settings", "env-a"))
	require.False(t, authz.CanAccessSurface(envSettingsPS, "settings.category.jobschedule", "env-a"))
	envSettingsPS.AddEnv("env-a", authz.PermJobsList)
	require.True(t, authz.CanAccessSurface(envSettingsPS, "settings.category.jobschedule", "env-a"))

	jobsOnlyPS := authz.NewPermissionSet()
	jobsOnlyPS.AddGlobal(authz.PermJobsList, authz.PermJobsRead)
	require.False(t, authz.CanAccessSurface(jobsOnlyPS, "settings.category.jobschedule", "env-a"))

	managerSettingsPS := authz.NewPermissionSet()
	managerSettingsPS.AddGlobal(authz.PermSettingsRead, authz.PermSettingsUpdate)
	require.False(t, authz.CanAccessSurface(managerSettingsPS, "settings.category.docker", "env-a"))
	require.False(t, authz.CanAccessSurface(managerSettingsPS, "settings.category.diagnostics", ""))

	editorPS := authz.NewPermissionSet()
	editorPS.AddGlobal(authz.BuiltInEditorPermissions()...)
	require.True(t, authz.CanAccessSurface(editorPS, "settings.category.docker", "env-a"))
	require.False(t, authz.CanAccessSurface(editorPS, "settings.category.diagnostics", ""))

	globalAdminPS := authz.NewPermissionSet()
	globalAdminPS.AddGlobal(authz.AllPermissions()...)
	require.True(t, globalAdminPS.IsGlobalAdmin())
	require.True(t, authz.CanAccessSurface(globalAdminPS, "settings.category.diagnostics", ""))
	require.True(t, authz.CanAccessSurface(authz.SudoPermissionSet(), "settings.category.diagnostics", ""))

	environmentAdminPS := authz.NewPermissionSet()
	environmentAdminPS.AddEnv("env-a", authz.AllPermissions()...)
	require.False(t, authz.CanAccessSurface(environmentAdminPS, "settings.category.diagnostics", "env-a"))
}

func TestCanAccessSurfaceGatesCreateAndEditRoutesOnTheirMutatingPermission(t *testing.T) {
	tests := []struct {
		surfaceID  string
		permission string
		global     bool
	}{
		{surfaceID: "route.projects.new", permission: authz.PermProjectsCreate},
		{surfaceID: "route.containers.new", permission: authz.PermContainersCreate},
		{surfaceID: "route.containers.edit", permission: authz.PermContainersUpdate},
		{surfaceID: "route.projects.templates.create", permission: authz.PermTemplatesCreate, global: true},
		{surfaceID: "route.projects.templates.default", permission: authz.PermTemplatesUpdate, global: true},
	}

	for _, tt := range tests {
		t.Run(tt.surfaceID, func(t *testing.T) {
			envGrant := authz.NewPermissionSet()
			envGrant.AddEnv("env-a", tt.permission)
			globalGrant := authz.NewPermissionSet()
			globalGrant.AddGlobal(tt.permission)

			require.True(t, authz.CanAccessSurface(globalGrant, tt.surfaceID, "env-b"))
			require.Equal(t, !tt.global, authz.CanAccessSurface(envGrant, tt.surfaceID, "env-a"))
			require.False(t, authz.CanAccessSurface(envGrant, tt.surfaceID, "env-b"))
		})
	}
}

func TestAccessSurfaceRegistryIsDefensiveAndInternallyConsistent(t *testing.T) {
	surfaces := authz.AccessSurfaces()
	require.NotEmpty(t, surfaces)

	surfaces[0].Permissions = append(surfaces[0].Permissions, "unknown:permission")
	surfaces[0].Children = append(surfaces[0].Children, "missing.child")

	fresh := authz.AccessSurfaces()
	require.NotContains(t, fresh[0].Permissions, "unknown:permission")
	require.NotContains(t, fresh[0].Children, "missing.child")

	for _, surface := range fresh {
		for _, perm := range surface.Permissions {
			require.True(t, authz.IsKnownPermission(perm), "surface %s references unknown permission %s", surface.ID, perm)
		}
		for _, childID := range surface.Children {
			_, ok := findAccessSurface(childID)
			require.True(t, ok, "surface %s references unknown child %s", surface.ID, childID)
		}
	}
}

func TestAccessSurfaceCategoryRegistryCoversBackendCategories(t *testing.T) {
	for _, category := range settingsInternal.NewSettingsSearchService().GetSettingsCategories() {
		_, ok := findAccessSurface("settings.category." + category.ID)
		require.True(t, ok, "settings category %s must have an access surface", category.ID)
	}
}

func TestPublishedAccessSurfaceURLsHaveFrontendRoutes(t *testing.T) {
	routesRoot := filepath.Join(repoRoot(t), "frontend", "src", "routes", "(app)")
	if _, err := os.Stat(routesRoot); err != nil {
		t.Skip("frontend route tree not available in Bazel sandbox")
	}

	for _, surface := range authz.AccessSurfaces() {
		if surface.URL == "" {
			continue
		}
		routePath := frontendRoutePath(routesRoot, surface.URL)
		_, err := os.Stat(routePath)
		require.NoError(t, err, "access surface %s URL %s must map to frontend route %s", surface.ID, surface.URL, routePath)
	}
}

func TestFrontendNavigationReferencesKnownAccessSurfaces(t *testing.T) {
	navPath := filepath.Join(repoRoot(t), "frontend", "src", "lib", "config", "navigation-config.ts")
	if _, err := os.Stat(navPath); err != nil {
		t.Skip("frontend navigation config not available in Bazel sandbox")
	}
	body, err := os.ReadFile(navPath)
	require.NoError(t, err)

	matches := regexp.MustCompile(`accessSurfaceId:\s*'([^']+)'`).FindAllStringSubmatch(string(body), -1)
	require.NotEmpty(t, matches)

	for _, match := range matches {
		require.Len(t, match, 2)
		_, ok := findAccessSurface(match[1])
		require.True(t, ok, "frontend navigation references unknown access surface %s", match[1])
	}
}

func requireAccessSurface(t *testing.T, id string) authz.AccessSurface {
	t.Helper()

	surface, ok := findAccessSurface(id)
	require.True(t, ok, "expected access surface %s to exist", id)

	return surface
}

func findAccessSurface(id string) (authz.AccessSurface, bool) {
	for _, surface := range authz.AccessSurfaces() {
		if surface.ID == id {
			return surface, true
		}
	}
	return authz.AccessSurface{}, false
}

func repoRoot(t *testing.T) string {
	t.Helper()

	// go test runs in the package directory; runtime.Caller breaks under -trimpath.
	wd, err := os.Getwd()
	require.NoError(t, err)
	return filepath.Clean(filepath.Join(wd, "..", "..", ".."))
}

func frontendRoutePath(routesRoot, url string) string {
	parts := strings.Split(strings.Trim(url, "/"), "/")
	for i, part := range parts {
		if strings.HasPrefix(part, "{") && strings.HasSuffix(part, "}") {
			parts[i] = "[" + strings.Trim(part, "{}") + "]"
			continue
		}
		if after, ok := strings.CutPrefix(part, ":"); ok {
			parts[i] = "[" + after + "]"
		}
	}
	return filepath.Join(append([]string{routesRoot}, parts...)...)
}
