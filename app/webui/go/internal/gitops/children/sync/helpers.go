package sync

import (
	"path"
	"path/filepath"
	"slices"

	kit "kit.getarcane.app"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/projects"
)

func overrideFileNameFor(repoPath string) string {
	name := path.Base(filepath.ToSlash(repoPath))
	return kit.Ternary(slices.Contains(projects.ComposeOverrideFileCandidates, name), name, projects.DefaultComposeOverrideFileName)
}
