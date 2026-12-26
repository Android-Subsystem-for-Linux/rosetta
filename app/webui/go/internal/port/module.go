package port

import (
	"net/http"

	"github.com/danielgtaylor/huma/v2"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
)

func RegisterPorts(api huma.API, portSvc *PortService) {
	h := &PortHandler{portService: portSvc}

	middleware.RegisterWithPermission(api, huma.Operation{
		OperationID: "list-ports",
		Method:      http.MethodGet,
		Path:        "/agents/{id}/ports",
		Summary:     "List port mappings",
		Tags:        []string{"Ports"},
		Security:    handlerutil.DefaultOperationSecurity(),
		Metadata:    map[string]any{authz.MetaEnvironmentAggregate: true},
	}, authz.PermContainersList, h.ListPorts)
}
