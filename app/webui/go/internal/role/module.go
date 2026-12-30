package role

import (
	"net/http"

	"github.com/danielgtaylor/huma/v2"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
)

type (
	Module struct {
		service *RoleService
	}
)

func New(service *RoleService) *Module {
	return &Module{service: service}
}

func (m *Module) Service() *RoleService {
	if m == nil {
		return nil
	}
	return m.service
}

func (m *Module) RegisterRoutes(api huma.API) {
	if m == nil {
		RegisterRoles(api, nil)
		return
	}
	RegisterRoles(api, m.service)
}

func RegisterRoles(api huma.API, roleService *RoleService) {
	h := &RoleHandler{roleService: roleService}

	huma.Register(api, huma.Operation{
		OperationID: "get-permissions-manifest",
		Method:      http.MethodGet,
		Path:        "/roles/permissions",
		Summary:     "Get the permission manifest",
		Description: "Returns every permission the server recognizes, grouped by resource.",
		Tags:        []string{"Roles"},
		Security:    handlerutil.DefaultOperationSecurity(),
	}, h.GetPermissionsManifest)
}
