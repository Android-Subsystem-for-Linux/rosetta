package auth

import (
	"bytes"
	"context"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/danielgtaylor/huma/v2"
	"github.com/danielgtaylor/huma/v2/adapters/humaecho"
	"github.com/go-openapi/testify/v2/require"
	"github.com/labstack/echo/v5"
	"github.com/lestrrat-go/jwx/v4/jwa"
	"github.com/lestrrat-go/jwx/v4/jwt"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"

	apikeyInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/apikey"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	sessionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/session"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/cookie"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	secureInput struct{}

	secureOutput struct {
		Body struct {
			UserID string `json:"userId"`
		} `json:"body"`
	}

	testOperationProvider struct {
		operation *huma.Operation
	}

	testApiKeyValidator struct {
		user *userInternal.User
		key  *apikeyInternal.ApiKey
	}

	testPermissionResolver struct{}
)

func TestNewHumaMiddleware_RejectsApiKeyOnBearerOnlyOperation(t *testing.T) {
	router := echo.New()
	apiGroup := router.Group("/api")

	humaConfig := huma.DefaultConfig("test", "1.0.0")
	humaConfig.Components.SecuritySchemes = map[string]*huma.SecurityScheme{
		"BearerAuth": {Type: "http", Scheme: "bearer"},
		"ApiKeyAuth": {Type: "apiKey", In: "header", Name: "X-API-Key"},
	}

	api := humaecho.NewWithGroup(router, apiGroup, humaConfig)
	api.UseMiddleware(NewHumaMiddleware(HumaMiddlewareParams{
		API:         api,
		AuthService: &AuthService{},
		Config:      &config.Config{},
	}))

	huma.Register(api, huma.Operation{
		OperationID: "bearer-only",
		Method:      http.MethodPost,
		Path:        "/bearer-only",
		Security:    []map[string][]string{{"BearerAuth": {}}},
	}, func(ctx context.Context, _ *secureInput) (*secureOutput, error) {
		require.FailNow(t, "handler must not be reached with API key auth")
		return &secureOutput{}, nil
	})

	req := httptest.NewRequest(http.MethodPost, "/api/bearer-only", http.NoBody)
	req.Header.Set("X-API-Key", "arc_whatever-valid-or-not-never-consulted")
	rec := httptest.NewRecorder()

	router.ServeHTTP(rec, req)

	require.Equal(t, http.StatusUnauthorized, rec.Code)
}

func TestParseSecurityRequirements(t *testing.T) {
	router := echo.New()
	apiGroup := router.Group("/api")
	humaConfig := huma.DefaultConfig("test", "1.0.0")
	humaConfig.Security = []map[string][]string{
		{"BearerAuth": {}},
		{"ApiKeyAuth": {}},
	}
	api := humaecho.NewWithGroup(router, apiGroup, humaConfig)

	testCases := []struct {
		name     string
		security []map[string][]string
		expected securityRequirements
	}{
		{
			name:     "nil operation security inherits top-level auth",
			security: nil,
			expected: securityRequirements{
				isRequired: true,
				bearerAuth: true,
				apiKeyAuth: true,
			},
		},
		{
			name:     "explicit empty security stays public",
			security: []map[string][]string{},
			expected: securityRequirements{},
		},
		{
			name: "explicit dual auth stays protected",
			security: []map[string][]string{
				{"BearerAuth": {}},
				{"ApiKeyAuth": {}},
			},
			expected: securityRequirements{
				isRequired: true,
				bearerAuth: true,
				apiKeyAuth: true,
			},
		},
		{
			name: "explicit api key auth stays api-key-only",
			security: []map[string][]string{
				{"ApiKeyAuth": {}},
			},
			expected: securityRequirements{
				isRequired: true,
				apiKeyAuth: true,
			},
		},
	}

	for _, testCase := range testCases {
		t.Run(testCase.name, func(t *testing.T) {
			require.Equal(t, testCase.expected, parseSecurityRequirements(api, testOperationProvider{
				operation: &huma.Operation{Security: testCase.security},
			}))
		})
	}
}

func TestNewHumaMiddleware_OpportunisticAuthOnPublicRoute(t *testing.T) {
	db := setupAuthMiddlewareTestDB(t)
	userSvc := userInternal.NewUserService(userInternal.UserServiceParams{
		DB:                   db,
		RevokeSessionsExcept: sessionInternal.RevokeAllUserSessionsExceptInDB,
	})
	sessionSvc := sessionInternal.NewSessionService(db)

	signingKey := newTestSigningKey()
	cfg := &config.Config{JWTRefreshExpiry: 24 * time.Hour}
	authSvc := NewAuthService(AuthServiceParams{
		TokenCache:     NewTokenCache(),
		UserService:    userSvc,
		SessionService: sessionSvc,
		Config:         cfg,
	}).WithSigningKey(signingKey)

	_, err := userSvc.CreateUser(t.Context(), &userInternal.User{
		ID:       "u-logout",
		Username: "logouttest",
	})
	require.NoError(t, err)

	exp := time.Now().Add(5 * time.Minute)
	localSession, _, err := sessionSvc.CreateSession(t.Context(), "u-logout", exp, types.SessionMeta{})
	require.NoError(t, err)

	claims := map[string]any{
		"jti":      "u-logout",
		"sub":      "access",
		"iat":      time.Now().Unix(),
		"exp":      exp.Unix(),
		"sid":      localSession.ID,
		"user_id":  "u-logout",
		"username": "logouttest",
		"roles":    []string{"user"},
	}
	token := signJWXToken(t, signingKey, claims)

	router := echo.New()
	apiGroup := router.Group("/api")
	humaConfig := huma.DefaultConfig("test", "1.0.0")
	humaConfig.Components.SecuritySchemes = map[string]*huma.SecurityScheme{
		"BearerAuth": {Type: "http", Scheme: "bearer"},
	}
	api := humaecho.NewWithGroup(router, apiGroup, humaConfig)
	api.UseMiddleware(NewHumaMiddleware(HumaMiddlewareParams{
		API:         api,
		AuthService: authSvc,
		Config:      &config.Config{},
	}))

	var sawSessionID string
	huma.Register(api, huma.Operation{
		OperationID: "public-with-session",
		Method:      http.MethodPost,
		Path:        "/public",
		Security:    []map[string][]string{},
	}, func(ctx context.Context, _ *secureInput) (*secureOutput, error) {
		if sid, ok := middleware.GetCurrentSessionIDFromContext(ctx); ok {
			sawSessionID = sid
		}
		return &secureOutput{}, nil
	})

	t.Run("populates session ID when valid token presented", func(t *testing.T) {
		sawSessionID = ""
		req := httptest.NewRequest(http.MethodPost, "/api/public", http.NoBody)
		req.AddCookie(&http.Cookie{Name: cookie.InsecureTokenCookieName, Value: token})
		rec := httptest.NewRecorder()
		router.ServeHTTP(rec, req)
		require.Equal(t, http.StatusOK, rec.Code)
		require.Equal(t, localSession.ID, sawSessionID)
	})

	t.Run("succeeds with no token", func(t *testing.T) {
		sawSessionID = ""
		req := httptest.NewRequest(http.MethodPost, "/api/public", http.NoBody)
		rec := httptest.NewRecorder()
		router.ServeHTTP(rec, req)
		require.Equal(t, http.StatusOK, rec.Code)
		require.Empty(t, sawSessionID)
	})

	t.Run("succeeds with invalid token (does not block)", func(t *testing.T) {
		sawSessionID = ""
		req := httptest.NewRequest(http.MethodPost, "/api/public", http.NoBody)
		req.Header.Set("Authorization", "Bearer not-a-valid-token")
		rec := httptest.NewRecorder()
		router.ServeHTTP(rec, req)
		require.Equal(t, http.StatusOK, rec.Code)
		require.Empty(t, sawSessionID)
	})
}

func TestNewHumaMiddleware_VersionMismatchIsRecoverable(t *testing.T) {
	db := setupAuthMiddlewareTestDB(t)
	userSvc := userInternal.NewUserService(userInternal.UserServiceParams{
		DB:                   db,
		RevokeSessionsExcept: sessionInternal.RevokeAllUserSessionsExceptInDB,
	})
	sessionSvc := sessionInternal.NewSessionService(db)

	signingKey := newTestSigningKey()
	browserSigningKey := bytes.Repeat([]byte{0x24}, browserSessionSigningKeySize)
	cfg := &config.Config{JWTRefreshExpiry: 24 * time.Hour}
	authSvc := NewAuthService(AuthServiceParams{
		TokenCache:     NewTokenCache(),
		UserService:    userSvc,
		SessionService: sessionSvc,
		Config:         cfg,
	}).WithSigningKey(signingKey)
	authSvc.browserSigningKey = browserSigningKey

	_, err := userSvc.CreateUser(t.Context(), &userInternal.User{
		ID:       "u-ver",
		Username: "vertest",
	})
	require.NoError(t, err)

	exp := time.Now().Add(5 * time.Minute)
	localSession, _, err := sessionSvc.CreateSession(t.Context(), "u-ver", exp, types.SessionMeta{})
	require.NoError(t, err)

	// An empty appVersion omits the claim, which passes the version check (no pin).
	mintToken := func(appVersion string) string {
		builder := jwt.NewBuilder().
			JwtID("browser-"+appVersion).
			Subject(browserTokenSubject).
			IssuedAt(time.Now()).
			Expiration(exp).
			Claim(claimSessionID, localSession.ID).
			Claim(claimUserID, "u-ver")
		if appVersion != "" {
			builder.Claim(claimAppVersion, appVersion)
		}
		token, buildErr := builder.Build()
		require.NoError(t, buildErr)
		signed, buildErr := jwt.Sign(token, jwt.WithKey(jwa.HS512(), browserSigningKey))
		require.NoError(t, buildErr)
		return string(signed)
	}

	router := echo.New()
	apiGroup := router.Group("/api")
	humaConfig := huma.DefaultConfig("test", "1.0.0")
	humaConfig.Components.SecuritySchemes = map[string]*huma.SecurityScheme{
		"BearerAuth": {Type: "http", Scheme: "bearer"},
	}
	api := humaecho.NewWithGroup(router, apiGroup, humaConfig)
	api.UseMiddleware(NewHumaMiddleware(HumaMiddlewareParams{
		API:         api,
		AuthService: authSvc,
		Config:      &config.Config{},
	}))

	huma.Register(api, huma.Operation{
		OperationID: "protected",
		Method:      http.MethodGet,
		Path:        "/protected",
		Security:    []map[string][]string{{"BearerAuth": {}}},
	}, func(_ context.Context, _ *secureInput) (*secureOutput, error) {
		return &secureOutput{}, nil
	})

	t.Run("version mismatch returns a recoverable 401 without clearing cookies", func(t *testing.T) {
		req := httptest.NewRequest(http.MethodGet, "/api/protected", http.NoBody)
		req.AddCookie(&http.Cookie{Name: cookie.InsecureTokenCookieName, Value: mintToken("v0.0.0-stale")})
		rec := httptest.NewRecorder()
		router.ServeHTTP(rec, req)

		require.Equal(t, http.StatusUnauthorized, rec.Code)
		require.Contains(t, rec.Body.String(), "Application has been updated")
		// The frontend recovers via refresh; clearing the cookies here would log the
		// user out on every self-update.
		require.Empty(t, rec.Header().Values("Set-Cookie"))
	})

	t.Run("token without a version pin still authenticates", func(t *testing.T) {
		token := mintToken("")
		req := httptest.NewRequest(http.MethodGet, "/api/protected", http.NoBody)
		req.AddCookie(&http.Cookie{Name: cookie.InsecureTokenCookieName, Value: token})
		rec := httptest.NewRecorder()
		router.ServeHTTP(rec, req)
		require.Equal(t, http.StatusOK, rec.Code)

		req = httptest.NewRequest(http.MethodGet, "/api/protected", http.NoBody)
		req.Header.Set("Authorization", "Bearer "+token)
		rec = httptest.NewRecorder()
		router.ServeHTTP(rec, req)
		require.Equal(t, http.StatusUnauthorized, rec.Code)
	})
}

func setupAuthMiddlewareTestDB(t *testing.T) *database.DB {
	t.Helper()
	db, err := gorm.Open(sqlite.Open(":memory:"), &gorm.Config{})
	require.NoError(t, err)
	require.NoError(t, db.AutoMigrate(&settingsInternal.SettingVariable{}, &userInternal.User{}, &sessionInternal.UserSession{}))
	testDB := &database.DB{DB: db}
	t.Cleanup(func() { require.NoError(t, testDB.Close()) })
	return testDB
}

func (p testOperationProvider) Operation() *huma.Operation {
	return p.operation
}

func (v testApiKeyValidator) ValidateApiKeyWithID(_ context.Context, rawKey string) (*userInternal.User, *apikeyInternal.ApiKey, error) {
	if rawKey == "valid-key" {
		return v.user, v.key, nil
	}
	return nil, nil, context.Canceled
}

func (testPermissionResolver) ResolvePermissions(_ context.Context, _ string) (*authz.PermissionSet, error) {
	ps := authz.NewPermissionSet()
	ps.AddGlobal("containers:list")
	return ps, nil
}

func (testPermissionResolver) ResolveApiKeyPermissions(_ context.Context, _ string) (*authz.PermissionSet, error) {
	ps := authz.NewPermissionSet()
	ps.AddGlobal("images:list")
	return ps, nil
}

func TestAuthMiddleware_ManagerAuthResolvesPermissionsByKeyKind(t *testing.T) {
	userID := "key-owner"
	owner := &userInternal.User{ID: userID, Username: "owner"}

	cases := []struct {
		name        string
		kind        string
		wantAllowed string
		wantDenied  string
	}{
		{name: "personal key inherits owner role permissions", kind: apikeyInternal.ApiKeyKindPersonal, wantAllowed: "containers:list", wantDenied: "images:list"},
		{name: "scoped key limited to its own grants", kind: apikeyInternal.ApiKeyKindScoped, wantAllowed: "images:list", wantDenied: "containers:list"},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			router := echo.New()
			router.Use(
				NewAuthMiddleware(nil, &config.Config{}).
					WithApiKeyValidator(testApiKeyValidator{
						user: owner,
						key:  &apikeyInternal.ApiKey{ID: "key-1", Kind: tc.kind, UserID: &userID},
					}).
					WithPermissionResolver(testPermissionResolver{}).
					Add(),
			)
			router.GET("/secure", func(c *echo.Context) error {
				ps, ok := c.Get("userPermissions").(*authz.PermissionSet)
				require.True(t, ok)
				require.True(t, ps.Allows(tc.wantAllowed, ""))
				require.False(t, ps.Allows(tc.wantDenied, ""))
				return c.JSON(http.StatusOK, map[string]any{"ok": true})
			})

			req := httptest.NewRequest(http.MethodGet, "/secure", http.NoBody)
			req.Header.Set("X-API-Key", "valid-key")
			rec := httptest.NewRecorder()

			router.ServeHTTP(rec, req)
			require.Equal(t, http.StatusOK, rec.Code)
		})
	}

	t.Run("browser cookie uses owner role permissions", func(t *testing.T) {
		ctx := t.Context()
		db := setupAuthMiddlewareTestDB(t)
		userSvc := userInternal.NewUserService(userInternal.UserServiceParams{
			DB:                   db,
			RevokeSessionsExcept: sessionInternal.RevokeAllUserSessionsExceptInDB,
		})
		sessionSvc := sessionInternal.NewSessionService(db)
		settingsSvc, err := newSettingsServiceForAuthTest(t, ctx, db)
		require.NoError(t, err)
		authSvc := newTestAuthService(t)
		authSvc.userService = userSvc
		authSvc.settingsService = settingsSvc
		authSvc.sessionService = sessionSvc

		browserUser := &userInternal.User{ID: "browser-owner", Username: "browser-owner"}
		_, err = userSvc.CreateUser(ctx, browserUser)
		require.NoError(t, err)
		expiresAt := time.Now().Add(time.Hour)
		browserSession, refreshJTI, err := sessionSvc.CreateSession(ctx, browserUser.ID, expiresAt, types.SessionMeta{})
		require.NoError(t, err)
		tokenPair, err := authSvc.buildTokenPair(ctx, browserUser, browserSession, refreshJTI)
		require.NoError(t, err)

		router := echo.New()
		router.Use(
			NewAuthMiddleware(authSvc, &config.Config{}).
				WithPermissionResolver(testPermissionResolver{}).
				Add(),
		)
		router.GET("/secure", func(c *echo.Context) error {
			ps, ok := c.Get("userPermissions").(*authz.PermissionSet)
			require.True(t, ok)
			require.True(t, ps.Allows("containers:list", ""))
			return c.NoContent(http.StatusOK)
		})

		req := httptest.NewRequest(http.MethodGet, "/secure", http.NoBody)
		req.Header.Set("Authorization", "Bearer "+tokenPair.BrowserToken)
		rec := httptest.NewRecorder()
		router.ServeHTTP(rec, req)
		require.Equal(t, http.StatusUnauthorized, rec.Code)

		req = httptest.NewRequest(http.MethodGet, "/secure", http.NoBody)
		req.AddCookie(&http.Cookie{Name: cookie.InsecureTokenCookieName, Value: tokenPair.BrowserToken})
		rec = httptest.NewRecorder()
		router.ServeHTTP(rec, req)
		require.Equal(t, http.StatusOK, rec.Code)
	})
}
