package policies

import (
	"net/http"

	"github.com/danielgtaylor/huma/v2"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
)

func RegisterRoutes(api huma.API, h *Handler) {
	middleware.RegisterWithPermission(api, huma.Operation{
		OperationID: "get-volume-backup-policy",
		Method:      http.MethodGet,
		Path:        "/agents/{id}/volumes/{volumeName}/backups/policy",
		Summary:     "Get volume backup policies",
		Tags:        []string{"Volume Backup"},
		Security:    handlerutil.DefaultOperationSecurity(),
	}, authz.PermVolumesRead, h.GetBackupPolicy)

	middleware.RegisterWithPermission(api, huma.Operation{
		OperationID: "update-volume-backup-policy",
		Method:      http.MethodPut,
		Path:        "/agents/{id}/volumes/{volumeName}/backups/policy",
		Summary:     "Update volume backup policies",
		Tags:        []string{"Volume Backup"},
		Security:    handlerutil.DefaultOperationSecurity(),
	}, authz.PermVolumesBackup, h.UpdateBackupPolicy)
}
