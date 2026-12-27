package build

import (
	"github.com/danielgtaylor/huma/v2"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/build/children/workspace"
	uploadInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/upload"
)

func RegisterBuildWorkspaces(api huma.API, buildService *BuildService, uploadService *uploadInternal.UploadService) {
	var workspaceService *workspace.Service
	if buildService != nil {
		workspaceService = buildService.workspace
	}
	workspace.Register(api, workspaceService, uploadService)
}
