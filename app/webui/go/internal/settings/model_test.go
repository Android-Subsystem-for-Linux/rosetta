package settings

import (
	"testing"

	"github.com/go-openapi/testify/v2/require"
)

func TestFieldVisibleForSettingVisibility(t *testing.T) {
	_, byKey := settingsFields()
	visibleKeys := func(visibility SettingVisibility) []string {
		keys := []string{}
		for key, field := range byKey {
			if fieldVisibleForSettingVisibility(field, visibility) {
				keys = append(keys, key)
			}
		}
		return keys
	}

	publicKeys := visibleKeys(SettingVisibilityPublic)
	require.Contains(t, publicKeys, "authLocalEnabled")
	require.Contains(t, publicKeys, "developmentBrandingEnabled")
	require.Contains(t, publicKeys, "metricsEnabled")
	require.NotContains(t, publicKeys, "dockerHost")
	require.NotContains(t, publicKeys, "enableGravatar")

	nonAdminKeys := visibleKeys(SettingVisibilityNonAdmin)
	require.Contains(t, nonAdminKeys, "dockerHost")
	require.Contains(t, nonAdminKeys, "enableGravatar")
	require.Contains(t, nonAdminKeys, "avatarMaxUploadSizeMb")
	require.Contains(t, nonAdminKeys, "baseServerUrl")
	require.Contains(t, nonAdminKeys, "defaultShell")
	require.NotContains(t, nonAdminKeys, "githubToken")

	require.Contains(t, visibleKeys(SettingVisibilityAll), "githubToken")
}

func TestSettingsFieldDefaultsPassValidation(t *testing.T) {
	fields, _ := settingsFields()
	for _, field := range fields {
		if field.isInternal {
			continue
		}
		require.NoError(t, validateValue(field, field.defaultValue), field.key)
	}
}
