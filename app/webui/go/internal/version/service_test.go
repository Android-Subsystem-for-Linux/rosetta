package version

import (
	"testing"

	"github.com/go-openapi/testify/v2/assert"
	"github.com/go-openapi/testify/v2/require"
)

func TestVersionServiceReportsLocalMetadataOnly(t *testing.T) {
	svc := NewVersionService(VersionServiceParams{
		AppVersion: "v1.2.3",
		Revision:   "abcdef1234567890",
	})

	latest, err := svc.GetLatestVersion(t.Context())
	require.NoError(t, err)
	assert.Equal(t, "v1.2.3", latest)
	assert.Empty(t, svc.ReleaseURL(latest))

	check, err := svc.GetVersionInformation(t.Context(), "v1.2.0")
	require.NoError(t, err)
	assert.Equal(t, "v1.2.0", check.CurrentVersion)
	assert.False(t, check.UpdateAvailable)

	info := svc.GetAppVersionInfo(t.Context())
	assert.Equal(t, "v1.2.3", info.CurrentVersion)
	assert.Equal(t, "v1.2.3", info.DisplayVersion)
	assert.True(t, info.IsSemverVersion)
	assert.True(t, info.IsStableVersion)
	assert.False(t, info.UpdateAvailable)
	assert.True(t, svc.IsNewer("v1.2.4", "v1.2.3"))
	assert.False(t, svc.IsNewer("v1.2.3", "v1.2.3"))
}
