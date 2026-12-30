package role

import (
	"context"
	"time"

	"github.com/danielgtaylor/huma/v2/conditional"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	RoleHandler struct {
		roleService *RoleService
	}

	GetPermissionsManifestInput struct {
		conditional.Params
	}

	GetPermissionsManifestOutput struct {
		ETag         string `header:"ETag"`
		CacheControl string `header:"Cache-Control"`
		Body         types.ApiResponse[types.PermissionsManifest]
	}
)

func (h *RoleHandler) GetPermissionsManifest(_ context.Context, input *GetPermissionsManifestInput) (*GetPermissionsManifestOutput, error) {
	etag := PermissionsManifestETag()
	if notModified := input.PreconditionFailed(etag, time.Time{}); notModified != nil {
		return nil, notModified
	}
	return &GetPermissionsManifestOutput{
		ETag:         `"` + etag + `"`,
		CacheControl: "private, no-cache",
		Body:         types.ApiResponse[types.PermissionsManifest]{Success: true, Data: BuildPermissionsManifest()},
	}, nil
}
