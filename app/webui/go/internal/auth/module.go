package auth

import (
	"net/http"

	"github.com/danielgtaylor/huma/v2"

	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
)

type (
	Module struct {
		service *AuthService
		user    *userInternal.UserService
	}
)

var buildableRoutes []func(huma.API, *AuthService)

func New(
	service *AuthService,
	userService *userInternal.UserService,
) *Module {
	return &Module{service: service, user: userService}
}

func (m *Module) Service() *AuthService {
	if m == nil {
		return nil
	}
	return m.service
}

func (m *Module) RegisterRoutes(api huma.API) {
	for _, register := range buildableRoutes {
		register(api, m.Service())
	}
	if m == nil {
		RegisterAuth(api, nil, nil)
		return
	}
	RegisterAuth(api, m.user, m.service)
}

func RegisterAuth(
	api huma.API,
	userService *userInternal.UserService,
	authService *AuthService,
) {
	h := &AuthHandler{
		userService: userService,
		authService: authService,
	}

	huma.Register(api, huma.Operation{
		OperationID: "get-current-user",
		Method:      http.MethodGet,
		Path:        "/auth/me",
		Summary:     "Get current user",
		Description: "Get the currently authenticated user's information",
		Tags:        []string{"Auth"},
		Security:    handlerutil.DefaultOperationSecurity(),
	}, h.GetCurrentUser)

	huma.Register(api, huma.Operation{
		OperationID: "get-session-bootstrap",
		Method:      http.MethodGet,
		Path:        "/auth/bootstrap",
		Summary:     "Get session bootstrap",
		Description: "Get the current user, app version, accessible environments, and permission manifest in one response",
		Tags:        []string{"Auth"},
		Security:    handlerutil.DefaultOperationSecurity(),
	}, h.GetSessionBootstrap)

	huma.Register(api, huma.Operation{
		OperationID: "refresh-token",
		Method:      http.MethodPost,
		Path:        "/auth/refresh",
		Summary:     "Refresh token",
		Description: "Obtain a new access token using a refresh token",
		Tags:        []string{"Auth"},
		Security:    []map[string][]string{},
	}, h.RefreshToken)

	huma.Register(api, huma.Operation{
		OperationID: "update-my-profile",
		Method:      http.MethodPatch,
		Path:        "/auth/me/profile",
		Summary:     "Update own profile",
		Description: "Update the current user's display name, email, and preferences.",
		Tags:        []string{"Auth"},
		Security:    handlerutil.DefaultOperationSecurity(),
	}, h.UpdateMyProfile)

	huma.Register(api, huma.Operation{
		OperationID: "get-my-backdrop",
		Method:      http.MethodGet,
		Path:        "/auth/me/backdrop",
		Summary:     "Get own background image",
		Description: "Get the current user's uploaded background image.",
		Tags:        []string{"Auth"},
		Security:    handlerutil.DefaultOperationSecurity(),
	}, h.GetMyBackdrop)

	huma.Register(api, huma.Operation{
		OperationID: "upload-my-backdrop",
		Method:      http.MethodPost,
		Path:        "/auth/me/backdrop",
		Summary:     "Upload own background image",
		Description: "Upload a background image (PNG, JPEG or WebP, up to 10 MB) shown behind the app. Replaces any existing upload.",
		Tags:        []string{"Auth"},
		Security:    handlerutil.DefaultOperationSecurity(),
		// Headroom over the image limit for the multipart envelope.
		MaxBodyBytes: userInternal.BackdropMaxBytes + 1<<20,
		RequestBody: &huma.RequestBody{
			Required: true,
			Content: map[string]*huma.MediaType{
				"multipart/form-data": {
					Schema: &huma.Schema{
						Type: "object",
						Properties: map[string]*huma.Schema{
							"file": {Type: "string", Format: "binary"},
						},
					},
				},
			},
		},
	}, h.UploadMyBackdrop)

	huma.Register(api, huma.Operation{
		OperationID: "delete-my-backdrop",
		Method:      http.MethodDelete,
		Path:        "/auth/me/backdrop",
		Summary:     "Delete own background image",
		Description: "Remove the current user's uploaded background image.",
		Tags:        []string{"Auth"},
		Security:    handlerutil.DefaultOperationSecurity(),
	}, h.DeleteMyBackdrop)
}
