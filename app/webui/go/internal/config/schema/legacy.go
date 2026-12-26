package schema

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"log/slog"
	"maps"
	"os"
	"slices"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

var (
	RetiredEnv  = []string{"JWT_SECRET", "WEBUI_VOLUME_WORKSPACE_MAX_DEPTH", "VOLUME_WORKSPACE_MAX_DEPTH"}
	invertedEnv = map[string]string{
		"ANALYTICS_DISABLED":    "WEBUI_ANALYTICS_ENABLED",
		"UPDATE_CHECK_DISABLED": "WEBUI_UPDATE_CHECK_ENABLED",
	}
	envFileSuffixes    = []string{"", "_FILE", "__FILE"}
	alreadyPrefixedEnv = []string{
		"WEBUI_BACKUP_VOLUME_NAME",
		"WEBUI_IN_CONTAINER",
		"WEBUI_UPGRADE_KEEP_CONTAINER",
		"WEBUI_ANALYTICS_ENABLED",
		"WEBUI_UPDATE_CHECK_ENABLED",
		"WEBUI_AGENT",
	}
)

func RenamedEnv() map[string]string {
	renamed := map[string]string{}
	for _, name := range slices.Concat(config.EnvNames(), settingsInternal.EnvNames(), []string{"WEBUI_AUTO_LOGIN_USERNAME", "WEBUI_AUTO_LOGIN_PASSWORD"}) {
		if name == "WEBUI_AGENT_LISTEN" || name == "WEBUI_AGENT_URL" {
			continue // Manager-only settings introduced after the v3 rename.
		}
		if legacy, ok := strings.CutPrefix(name, "WEBUI_"); ok && !slices.Contains(alreadyPrefixedEnv, name) {
			renamed[legacy] = name
		}
		if suffix, ok := strings.CutPrefix(name, "WEBUI_AGENT"); ok {
			renamed["EDGE"+cmp.Or(suffix, "_AGENT")] = name
		}
	}
	return renamed
}

func ManifestEnvironment(manifest types.RecoveryManifest) map[string]string {
	if manifest.FormatVersion >= types.RecoveryManifestProjectsFormatVersion {
		return manifest.Environment
	}
	renamed := RenamedEnv()
	environment := make(map[string]string, len(manifest.Environment))
	for name, value := range manifest.Environment {
		target, legacy := renamed[name]
		if _, exists := manifest.Environment[target]; legacy && !exists {
			name = target
		}
		environment[name] = value
	}
	return environment
}

func CheckLegacyEnv(ctx context.Context) error {
	renamed := RenamedEnv()
	var errs []error
	for _, legacy := range slices.Sorted(maps.Keys(renamed)) {
		if slices.ContainsFunc(envFileSuffixes, func(suffix string) bool {
			return os.Getenv(renamed[legacy]+suffix) != ""
		}) {
			continue
		}
		for _, suffix := range envFileSuffixes {
			if os.Getenv(legacy+suffix) != "" {
				errs = append(errs, fmt.Errorf("rename %s to %s", legacy+suffix, renamed[legacy]+suffix))
			}
		}
	}
	for _, legacy := range slices.Sorted(maps.Keys(invertedEnv)) {
		if os.Getenv(legacy) != "" && os.Getenv(invertedEnv[legacy]) == "" {
			errs = append(errs, fmt.Errorf("replace %s=true with %s=false", legacy, invertedEnv[legacy]))
		}
	}
	for _, retired := range RetiredEnv {
		for _, suffix := range envFileSuffixes {
			if os.Getenv(retired+suffix) != "" {
				slog.WarnContext(ctx, "Retired environment variable is set and no longer used; remove it from your environment", "env", retired+suffix)
			}
		}
	}
	if err := errors.Join(errs...); err != nil {
		return fmt.Errorf("legacy environment variables are no longer read:\n%w", err)
	}
	return nil
}
