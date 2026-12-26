package releasenotes

import (
	"net/http"

	"github.com/danielgtaylor/huma/v2"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
)

func RegisterRoutes(api huma.API, h *Handler) {
	middleware.RegisterWithPermission(api, huma.Operation{
		OperationID: "get-image-release-notes",
		Method:      http.MethodGet,
		Path:        "/agents/{id}/images/updates/releasenotes",
		Summary:     "Get image release notes",
		Description: "Get release notes for the target version of an image update",
		Tags:        []string{"Image Updates"},
		Security:    handlerutil.DefaultOperationSecurity(),
	}, authz.PermImageUpdatesRead, h.GetReleaseNotes)
}
