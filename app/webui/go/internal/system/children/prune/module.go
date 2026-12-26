package prune

import (
	"net/http"

	"github.com/danielgtaylor/huma/v2"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
)

func RegisterRoutes(api huma.API, h *Handler) {
	middleware.RegisterWithPermission(api, huma.Operation{
		OperationID: "prune-all",
		Method:      http.MethodPost,
		Path:        "/agents/{id}/system/prune",
		Summary:     "Prune Docker resources",
		Description: "Remove unused Docker resources (containers, images, volumes, networks); a comma-separated environment list requires system:prune in every one",
		Tags:        []string{"System"},
		Security:    handlerutil.DefaultOperationSecurity(),
		Metadata:    map[string]any{authz.MetaEnvironmentAggregate: true},
	}, authz.PermSystemPrune, h.PruneAll)

	middleware.RegisterWithPermission(api, huma.Operation{
		OperationID: "df",
		Method:      http.MethodGet,
		Path:        "/agents/{id}/system/df",
		Summary:     "Get reclaimable disk usage",
		Description: "Get the disk space held by unused images, build cache, unused volumes, and stopped containers",
		Tags:        []string{"System"},
		Security:    handlerutil.DefaultOperationSecurity(),
		Metadata:    map[string]any{authz.MetaEnvironmentAggregate: true},
	}, authz.PermSystemRead, h.GetDiskUsage)
}
