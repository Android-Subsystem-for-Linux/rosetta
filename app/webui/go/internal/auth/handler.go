package auth

import (
	"cmp"
	"context"
	"errors"
	"log/slog"
	"mime/multipart"
	"net/http"
	"strings"

	"github.com/danielgtaylor/huma/v2"
	"github.com/labstack/echo/v5"

	kit "kit.getarcane.app"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/cookie"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	AuthHandler struct {
		userService *userInternal.UserService
		authService *AuthService
	}

	RefreshTokenInput struct {
		Body                  *types.AuthRefresh `required:"false"`
		UserAgent             string             `header:"User-Agent"`
		SecureRefreshCookie   string             `cookie:"__Secure-refresh" doc:"Refresh cookie (HTTPS)"`
		InsecureRefreshCookie string             `cookie:"refresh" doc:"Refresh cookie (HTTP)"`
	}

	RefreshTokenOutput struct {
		SetCookie []string `header:"Set-Cookie" doc:"Updated session cookie"`
		Body      types.ApiResponse[types.TokenRefreshResponse]
	}

	UpdateMyProfileInput struct {
		types.Update[types.User]
	}

	UploadMyBackdropInput struct {
		RawBody multipart.Form `contentType:"multipart/form-data"`
	}

	GetMyBackdropOutput struct {
		ContentType         string `header:"Content-Type"`
		CacheControl        string `header:"Cache-Control"`
		XContentTypeOptions string `header:"X-Content-Type-Options"`
		Body                []byte
	}

	securityRequirements struct {
		isRequired bool
		bearerAuth bool
	}

	operationProvider interface {
		Operation() *huma.Operation
	}

	HumaMiddlewareParams struct {
		API          huma.API
		AuthService  *AuthService
		PermResolver PermissionResolver
		Config       *config.Config
	}

	AuthOptions struct {
		AdminRequired   bool
		SuccessOptional bool
	}

	PermissionResolver interface {
		ResolvePermissions(ctx context.Context, userID string) (*authz.PermissionSet, error)
	}

	AuthMiddleware struct {
		authService  *AuthService
		roleResolver PermissionResolver
		cfg          *config.Config
		options      AuthOptions
	}
)

func (h *AuthHandler) GetCurrentUser(ctx context.Context, _ *struct{}) (*handlerutil.Out[types.User], error) {
	currentUser, err := requireUser(ctx)
	if err != nil {
		return nil, err
	}
	userModel, err := h.userService.GetUser(ctx, currentUser.ID)
	if err != nil {
		return nil, huma.Error500InternalServerError("Failed to get user information")
	}

	out, err := h.userService.ToUserResponseDto(ctx, *userModel)
	if err != nil {
		return nil, huma.Error500InternalServerError("Failed to map user")
	}

	return &handlerutil.Out[types.User]{
		Body: types.ApiResponse[types.User]{
			Success: true,
			Data:    out,
		},
	}, nil
}

func (h *AuthHandler) GetSessionBootstrap(ctx context.Context, _ *struct{}) (*handlerutil.Out[types.SessionBootstrap], error) {
	currentUser, err := requireUser(ctx)
	if err != nil {
		return nil, err
	}
	ps, _ := middleware.PermissionsFromContext(ctx)
	bootstrap, err := h.authService.GetSessionBootstrap(ctx, currentUser.ID, ps)
	if err != nil {
		return nil, huma.Error500InternalServerError("Failed to load session")
	}

	return &handlerutil.Out[types.SessionBootstrap]{
		Body: types.ApiResponse[types.SessionBootstrap]{
			Success: true,
			Data:    *bootstrap,
		},
	}, nil
}

func (h *AuthHandler) RefreshToken(ctx context.Context, input *RefreshTokenInput) (*RefreshTokenOutput, error) {
	refreshToken := cmp.Or(kit.FromPtr(input.Body).RefreshToken, input.SecureRefreshCookie, input.InsecureRefreshCookie)
	if refreshToken == "" {
		return nil, huma.Error401Unauthorized("Invalid or expired refresh token")
	}
	tokenPair, err := h.authService.RefreshToken(ctx, refreshToken, handlerutil.SessionMetaFromContext(ctx, input.UserAgent))
	if err != nil {
		switch {
		case errors.Is(err, common.ErrInvalidToken),
			errors.Is(err, common.ErrExpiredToken),
			errors.Is(err, common.ErrTokenValidation),
			errors.Is(err, common.ErrSessionRevoked),
			errors.Is(err, common.ErrTokenVersionMismatch),
			errors.Is(err, common.ErrUserNotFound):
			return nil, huma.Error401Unauthorized("Invalid or expired refresh token")
		default:
			return nil, huma.Error500InternalServerError("Failed to refresh token")
		}
	}

	return &RefreshTokenOutput{
		SetCookie: tokenPair.CookieHeaders(cookie.SecureCookieFromContext(ctx)),
		Body: types.ApiResponse[types.TokenRefreshResponse]{
			Success: true,
			Data: types.TokenRefreshResponse{
				Token:        tokenPair.AccessToken,
				RefreshToken: tokenPair.RefreshToken,
				ExpiresAt:    tokenPair.ExpiresAt,
			},
		},
	}, nil
}

func (h *AuthHandler) UpdateMyProfile(ctx context.Context, input *UpdateMyProfileInput) (*handlerutil.Out[types.User], error) {
	currentUser, err := requireUser(ctx)
	if err != nil {
		return nil, err
	}

	submitted, err := input.SubmittedFields()
	if err != nil {
		return nil, huma.Error400BadRequest("invalid request body")
	}

	var preferencesPatch *types.UserPreferences
	if p := input.Body.Preferences; submitted["preferences"] {
		if v := kit.FromPtr(p.AccentColor); v != "" && v != "default" && !types.SafeAccentColor.MatchString(v) {
			return nil, huma.Error400BadRequest("invalid accentColor value")
		}
		if v := p.EnvironmentColors; v != nil {
			for id, color := range *v {
				if len(*v) > 1000 || id == "" || len(id) > 64 || !types.SafeAccentColor.MatchString(color) {
					return nil, huma.Error400BadRequest("invalid environmentColors value")
				}
			}
		}
		if v := p.DefaultLandingPage; v != nil && (!strings.HasPrefix(*v, "/") || strings.HasPrefix(*v, "//")) {
			return nil, huma.Error400BadRequest("invalid defaultLandingPage value")
		}
		preferencesPatch = &p
	}

	updated, err := h.userService.UpdateProfile(ctx, currentUser.ID, userInternal.ProfileUpdate{
		DisplayName:       input.Body.DisplayName,
		UpdateDisplayName: submitted["displayName"],
		Email:             input.Body.Email,
		UpdateEmail:       submitted["email"],
		Locale:            input.Body.Locale,
		UpdateLocale:      submitted["locale"],
		TimeFormat:        input.Body.TimeFormat,
		UpdateTimeFormat:  submitted["timeFormat"],
		FontSize:          input.Body.FontSize,
		UpdateFontSize:    submitted["fontSize"],
		Preferences:       preferencesPatch,
	})
	if err != nil {
		if errors.Is(err, userInternal.ErrEmailTaken) {
			return nil, huma.Error409Conflict(userInternal.ErrEmailTaken.Error())
		}
		if errors.Is(err, common.ErrValidation) {
			return nil, handlerutil.APIError(err)
		}
		return nil, huma.Error500InternalServerError("Failed to update user")
	}
	h.authService.tokens.InvalidateUser(updated.ID)

	out, err := h.userService.ToUserResponseDto(ctx, *updated)
	if err != nil {
		return nil, huma.Error500InternalServerError("Failed to map user")
	}

	return &handlerutil.Out[types.User]{
		Body: types.ApiResponse[types.User]{
			Success: true,
			Data:    out,
		},
	}, nil
}

func (h *AuthHandler) UploadMyBackdrop(ctx context.Context, input *UploadMyBackdropInput) (*handlerutil.Out[types.User], error) {
	currentUser, err := requireUser(ctx)
	if err != nil {
		return nil, err
	}

	files := input.RawBody.File["file"]
	if len(files) == 0 {
		return nil, huma.Error400BadRequest("no file uploaded; include a 'file' field in the multipart form")
	}
	f, err := files[0].Open()
	if err != nil {
		return nil, huma.Error500InternalServerError("failed to read uploaded file: " + err.Error())
	}
	defer func() { _ = f.Close() }()

	if uploadErr := h.userService.UploadBackdrop(ctx, currentUser.ID, f); uploadErr != nil {
		if errors.Is(uploadErr, common.ErrValidation) {
			return nil, handlerutil.APIError(uploadErr)
		}
		slog.ErrorContext(ctx, "Failed to save background image", "userId", currentUser.ID, "error", uploadErr)
		return nil, huma.Error500InternalServerError("failed to save background image")
	}
	return h.refreshedUserOut(ctx, currentUser.ID)
}

func (h *AuthHandler) DeleteMyBackdrop(ctx context.Context, _ *struct{}) (*handlerutil.Out[types.User], error) {
	currentUser, err := requireUser(ctx)
	if err != nil {
		return nil, err
	}

	if deleteErr := h.userService.DeleteBackdrop(ctx, currentUser.ID); deleteErr != nil {
		slog.ErrorContext(ctx, "Failed to delete background image", "userId", currentUser.ID, "error", deleteErr)
		return nil, huma.Error500InternalServerError("failed to delete background image")
	}
	return h.refreshedUserOut(ctx, currentUser.ID)
}

func (h *AuthHandler) GetMyBackdrop(ctx context.Context, _ *struct{}) (*GetMyBackdropOutput, error) {
	currentUser, err := requireUser(ctx)
	if err != nil {
		return nil, err
	}

	data, mimeType, err := h.userService.GetBackdrop(ctx, currentUser.ID)
	if err != nil {
		return nil, handlerutil.APIError(err)
	}
	return &GetMyBackdropOutput{
		ContentType:         mimeType,
		CacheControl:        "private, max-age=31536000, immutable",
		XContentTypeOptions: "nosniff",
		Body:                data,
	}, nil
}

// refreshedUserOut drops the user from the token cache and returns the reloaded user.
func (h *AuthHandler) refreshedUserOut(ctx context.Context, userID string) (*handlerutil.Out[types.User], error) {
	h.authService.tokens.InvalidateUser(userID)

	updatedUser, err := h.userService.GetUser(ctx, userID)
	if err != nil {
		return nil, huma.Error500InternalServerError("Failed to get user information")
	}

	out, err := h.userService.ToUserResponseDto(ctx, *updatedUser)
	if err != nil {
		return nil, huma.Error500InternalServerError("Failed to map user")
	}

	return &handlerutil.Out[types.User]{
		Body: types.ApiResponse[types.User]{
			Success: true,
			Data:    out,
		},
	}, nil
}

func parseSecurityRequirements(api huma.API, ctx operationProvider) securityRequirements {
	reqs := securityRequirements{}
	if ctx.Operation() == nil {
		return reqs
	}

	security := ctx.Operation().Security
	if security == nil && api != nil && api.OpenAPI() != nil {
		security = api.OpenAPI().Security
	}
	if len(security) == 0 {
		return reqs
	}

	optional := false
	for _, secReq := range security {
		if len(secReq) == 0 {
			optional = true
			continue
		}
		if _, ok := secReq["BearerAuth"]; ok {
			reqs.bearerAuth = true
		}
	}

	reqs.isRequired = !optional && reqs.bearerAuth

	return reqs
}

func tryBearerAuth(ctx huma.Context, authService *AuthService) (*userInternal.User, string, string, error) {
	token, fromCookie := extractBearerToken(ctx)
	if token == "" {
		return nil, "", "", nil
	}
	return kit.Ternary(fromCookie, authService.VerifyBrowserToken, authService.VerifyToken)(ctx.Context(), token)
}

func NewHumaMiddleware(p HumaMiddlewareParams) func(ctx huma.Context, next func(huma.Context)) {
	return func(ctx huma.Context, next func(huma.Context)) {
		ctx = huma.WithContext(ctx, context.WithValue(ctx.Context(), middleware.ContextKeyRemoteAddr, ctx.RemoteAddr()))
		if _, ownAccess := kit.FromPtr(ctx.Operation()).Metadata[authz.MetaAccess]; ownAccess {
			next(ctx)
			return
		}

		reqs := parseSecurityRequirements(p.API, ctx)
		if !reqs.isRequired {
			if authenticatedUser, sessionID, sessionSource, err := tryBearerAuth(ctx, p.AuthService); err == nil && authenticatedUser != nil &&
				p.AuthService.RequirePasswordChanged(authenticatedUser, kit.FromPtr(ctx.Operation()).OperationID) == nil {
				newCtx := setUserInContext(ctx.Context(), authenticatedUser, resolveUserPermissions(ctx.Context(), p.PermResolver, authenticatedUser))
				newCtx = context.WithValue(newCtx, middleware.ContextKeyCurrentSessionID, sessionID)
				newCtx = context.WithValue(newCtx, middleware.ContextKeyCurrentSessionSource, sessionSource)
				ctx = huma.WithContext(ctx, newCtx)
			}
			next(ctx)
			return
		}

		if reqs.bearerAuth {
			nextCtx, handled := handleBearerAuth(p.API, ctx, p.AuthService, p.PermResolver)
			if handled {
				if nextCtx != nil {
					next(nextCtx)
				}
				return
			}
		}

		_ = huma.WriteErr(p.API, ctx, http.StatusUnauthorized, "Unauthorized: valid authentication required")
	}
}

func handleBearerAuth(api huma.API, ctx huma.Context, authService *AuthService, permResolver PermissionResolver) (huma.Context, bool) {
	authenticatedUser, sessionID, sessionSource, err := tryBearerAuth(ctx, authService)
	if err == nil && authenticatedUser != nil {
		if gateErr := authService.RequirePasswordChanged(authenticatedUser, kit.FromPtr(ctx.Operation()).OperationID); gateErr != nil {
			_ = huma.WriteErr(api, ctx, http.StatusForbidden, gateErr.Error())
			return nil, true
		}
		ps := resolveUserPermissions(ctx.Context(), permResolver, authenticatedUser)
		newCtx := setUserInContext(ctx.Context(), authenticatedUser, ps)
		newCtx = context.WithValue(newCtx, middleware.ContextKeyCurrentSessionID, sessionID)
		newCtx = context.WithValue(newCtx, middleware.ContextKeyCurrentSessionSource, sessionSource)
		return huma.WithContext(ctx, newCtx), true
	}
	if errors.Is(err, common.ErrTokenVersionMismatch) {
		_ = huma.WriteErr(api, ctx, http.StatusUnauthorized, "Application has been updated. Refreshing session.")
		return nil, true
	}
	if errors.Is(err, common.ErrSessionRevoked) || errors.Is(err, common.ErrTokenValidation) {
		for _, cookieHeader := range cookie.BuildClearTokenCookieStringsFor(cookie.SecureCookieFromContext(ctx.Context())) {
			ctx.AppendHeader("Set-Cookie", cookieHeader)
		}
		_ = huma.WriteErr(api, ctx, http.StatusUnauthorized, "Session expired. Please log in again.")
		return nil, true
	}
	return nil, false
}

func resolveUserPermissions(ctx context.Context, permResolver PermissionResolver, authenticatedUser *userInternal.User) *authz.PermissionSet {
	if permResolver == nil || authenticatedUser == nil {
		return nil
	}
	ps, err := permResolver.ResolvePermissions(ctx, authenticatedUser.ID)
	if err != nil {
		slog.WarnContext(ctx, "failed to resolve user permissions", "error", err, "userId", authenticatedUser.ID)
		return nil
	}
	return ps
}

func extractBearerToken(ctx huma.Context) (string, bool) {
	authHeader := ctx.Header("Authorization")
	if len(authHeader) > 7 && strings.ToLower(authHeader[:7]) == "bearer " {
		return authHeader[7:], false
	}

	if cookieHeader := ctx.Header("Cookie"); cookieHeader != "" {
		if token, err := cookie.GetTokenCookie(&http.Request{Header: http.Header{"Cookie": []string{cookieHeader}}}); err == nil {
			return token, true
		}
	}

	return "", false
}

func setUserInContext(ctx context.Context, authenticatedUser *userInternal.User, ps *authz.PermissionSet) context.Context {
	if ps == nil {
		ps = authz.NewPermissionSet()
	}
	ctx = context.WithValue(ctx, middleware.ContextKeyUserID, authenticatedUser.ID)
	ctx = context.WithValue(ctx, types.CurrentUserContextKey{}, authenticatedUser)
	ctx = context.WithValue(ctx, middleware.ContextKeyUserPermissions, ps)
	ctx = context.WithValue(ctx, middleware.ContextKeyIsServiceAccount, authenticatedUser.IsServiceAccount)
	return ctx
}

func NewAuthMiddleware(authService *AuthService, cfg *config.Config) *AuthMiddleware {
	return &AuthMiddleware{
		authService: authService,
		cfg:         cfg,
		options:     AuthOptions{},
	}
}

func (m *AuthMiddleware) WithPermissionResolver(resolver PermissionResolver) *AuthMiddleware {
	clone := *m
	clone.roleResolver = resolver
	return &clone
}

func (m *AuthMiddleware) WithAdminNotRequired() *AuthMiddleware {
	clone := *m
	clone.options.AdminRequired = false
	return &clone
}

func (m *AuthMiddleware) WithAdminRequired() *AuthMiddleware {
	clone := *m
	clone.options.AdminRequired = true
	return &clone
}

func (m *AuthMiddleware) Add() echo.MiddlewareFunc {
	return func(next echo.HandlerFunc) echo.HandlerFunc {
		return func(c *echo.Context) error {
			return m.managerAuth(c.Request().Context(), c, next)
		}
	}
}

func (m *AuthMiddleware) managerAuth(ctx context.Context, c *echo.Context, next echo.HandlerFunc) error {
	req := c.Request()
	token, hasBearer := strings.CutPrefix(req.Header.Get("Authorization"), "Bearer ")
	if !hasBearer {
		token, _ = cookie.GetTokenCookie(req)
	}
	if token == "" {
		if m.options.SuccessOptional {
			return next(c)
		}
		return c.JSON(http.StatusUnauthorized, common.APIError{
			Code:    common.APIErrorCodeUnauthorized,
			Message: "Authentication required",
		})
	}

	verify := kit.Ternary(hasBearer, m.authService.VerifyToken, m.authService.VerifyBrowserToken)
	authenticatedUser, sessionID, sessionSource, err := verify(ctx, token)
	if err != nil {
		if errors.Is(err, common.ErrTokenVersionMismatch) {
			return c.JSON(http.StatusUnauthorized, common.APIError{
				Code:    common.APIErrorCodeUnauthorized,
				Message: "Application has been updated. Refreshing session.",
			})
		}

		if errors.Is(err, common.ErrSessionRevoked) || errors.Is(err, common.ErrTokenValidation) {
			cookie.ClearTokenCookie(c.Response(), req)
			return c.JSON(http.StatusUnauthorized, common.APIError{
				Code:    common.APIErrorCodeUnauthorized,
				Message: "Session expired. Please log in again.",
			})
		}

		if m.options.SuccessOptional {
			return next(c)
		}
		return c.JSON(http.StatusUnauthorized, common.APIError{
			Code:    common.APIErrorCodeUnauthorized,
			Message: "Invalid or expired token",
		})
	}

	if gateErr := m.authService.RequirePasswordChanged(authenticatedUser, ""); gateErr != nil {
		return c.JSON(http.StatusForbidden, common.APIError{
			Code:    common.APIErrorCodePasswordChangeRequired,
			Message: gateErr.Error(),
		})
	}

	ps := m.resolvePermissionsOrDeny(ctx, authenticatedUser)
	c.Set(string(middleware.ContextKeyUserID), authenticatedUser.ID)
	c.Set(string(middleware.ContextKeyCurrentUser), authenticatedUser)
	c.Set(string(middleware.ContextKeyCurrentSessionID), sessionID)
	c.Set(string(middleware.ContextKeyCurrentSessionSource), sessionSource)
	c.Set(string(middleware.ContextKeyUserPermissions), ps)
	return m.authorizeAndContinue(c, next, ps)
}

func (m *AuthMiddleware) authorizeAndContinue(c *echo.Context, next echo.HandlerFunc, ps *authz.PermissionSet) error {
	if m.options.AdminRequired && !ps.IsGlobalAdmin() {
		return c.JSON(http.StatusForbidden, common.APIError{
			Code:    "FORBIDDEN",
			Message: "You don't have permission to access this resource",
		})
	}
	return next(c)
}

func (m *AuthMiddleware) resolvePermissionsOrDeny(ctx context.Context, authenticatedUser *userInternal.User) *authz.PermissionSet {
	if authenticatedUser == nil {
		return authz.NewPermissionSet()
	}
	ps, err := m.roleResolver.ResolvePermissions(ctx, authenticatedUser.ID)
	if err != nil || ps == nil {
		slog.WarnContext(ctx, "failed to resolve user permissions for Echo auth", "error", err)
		return authz.NewPermissionSet()
	}
	return ps
}
