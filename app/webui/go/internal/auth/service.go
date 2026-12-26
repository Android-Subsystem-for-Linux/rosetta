package auth

import (
	"cmp"
	"context"
	"crypto/mldsa"
	"errors"
	"fmt"
	"log/slog"
	"maps"
	"slices"
	"strings"
	"sync"
	"time"
	"uuid"

	"github.com/lestrrat-go/jwx/v4/jwa"
	"github.com/lestrrat-go/jwx/v4/jwt"
	"go.uber.org/fx"
	"golang.org/x/sync/errgroup"

	kit "kit.getarcane.app"
	"kit.getarcane.app/concurrency"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	eventInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/event"
	roleInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/role"
	sessionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/session"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	versionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/version"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/cookie"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/pagination"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	TokenPair struct {
		ExpiresAt        time.Time `json:"expiresAt"`
		RefreshExpiresAt time.Time `json:"-"`
		AccessToken      string    `json:"accessToken"`
		BrowserToken     string    `json:"-"`
		RefreshToken     string    `json:"refreshToken"`
		BrowserRefresh   string    `json:"-"`
	}

	AuthService struct {
		db                *database.DB
		userService       *userInternal.UserService
		settingsService   *settingsInternal.SettingsService
		eventService      *eventInternal.EventService
		sessionService    *sessionInternal.SessionService
		roleService       *roleInternal.RoleService
		environmentLister *environmentInternal.Lister
		versionService    *versionInternal.VersionService
		signingKey        *mldsa.PrivateKey
		config            *config.Config
		tokens            *TokenCache
		dummyHash         string
		browserSigningKey []byte
		refreshExpiry     time.Duration
		signingKeyMu      sync.Mutex
		dummyMu           sync.Mutex
	}

	AuthServiceParams struct {
		fx.In

		DB                *database.DB
		UserService       *userInternal.UserService
		SettingsService   *settingsInternal.SettingsService
		EventService      *eventInternal.EventService
		SessionService    *sessionInternal.SessionService
		RoleService       *roleInternal.RoleService
		EnvironmentLister *environmentInternal.Lister
		TokenCache        *TokenCache
		VersionService    *versionInternal.VersionService
		Config            *config.Config
	}

	ChangePasswordRequest struct {
		UserID           string
		CurrentPassword  string
		NewPassword      string
		CurrentSessionID string
	}
)

const (
	sessionBootstrapVersionTimeout = 2 * time.Second
)

var (
	ErrInvalidCredentials = errors.New("invalid credentials")
	ErrLocalAuthDisabled  = errors.New("local authentication is disabled")
	ErrOidcAuthDisabled   = errors.New("OIDC authentication is disabled")
	ErrMFARequired        = errors.New("multi-factor authentication is required")

	ErrPasswordChangeRequired = common.Classify(common.ErrForbidden, errors.New("password change required"))

	passwordChangeAllowedOperations = []string{"get-current-user", "get-session-bootstrap", "get-permissions-manifest", "change-password", "logout"}
)

func (p *TokenPair) CookieHeaders(secure bool) []string {
	return append(
		cookie.BuildTokenCookieStringFor(max(int(time.Until(p.ExpiresAt).Seconds()), 0)+60, p.BrowserToken, secure),
		cookie.BuildRefreshCookieStringFor(int(time.Until(p.RefreshExpiresAt).Seconds()), p.BrowserRefresh, secure),
	)
}

func (s *AuthService) dummyPasswordHash(ctx context.Context) (string, error) {
	s.dummyMu.Lock()
	defer s.dummyMu.Unlock()
	if s.dummyHash != "" {
		return s.dummyHash, nil
	}
	hash, err := s.userService.HashPassword(ctx, uuid.New().String())
	if err != nil {
		return "", fmt.Errorf("failed to prepare dummy password hash: %w", err)
	}
	s.dummyHash = hash
	return hash, nil
}

func NewAuthService(p AuthServiceParams) *AuthService {
	return &AuthService{
		db:                p.DB,
		userService:       p.UserService,
		settingsService:   p.SettingsService,
		eventService:      p.EventService,
		sessionService:    p.SessionService,
		roleService:       p.RoleService,
		environmentLister: p.EnvironmentLister,
		versionService:    p.VersionService,
		refreshExpiry:     p.Config.JWTRefreshExpiry,
		config:            p.Config,
		tokens:            p.TokenCache,
	}
}

func (s *AuthService) GetSessionBootstrap(ctx context.Context, userID string, ps *authz.PermissionSet) (*types.SessionBootstrap, error) {
	userModel, getUserErr := s.userService.GetUser(ctx, userID)
	if getUserErr != nil {
		return nil, fmt.Errorf("failed to get user: %w", getUserErr)
	}
	var (
		currentUser  types.User
		versionInfo  *types.VersionInfo
		environments types.Paginated[types.Environment]
	)
	group, groupCtx := errgroup.WithContext(ctx)
	group.Go(func() error {
		var err error
		currentUser, err = s.userService.ToUserResponseDto(groupCtx, *userModel)
		if err != nil {
			return fmt.Errorf("failed to map user: %w", err)
		}
		return nil
	})
	group.Go(func() error {
		versionCtx, cancel := context.WithTimeout(groupCtx, sessionBootstrapVersionTimeout)
		defer cancel()
		versionInfo = s.versionService.GetAppVersionInfo(versionCtx)
		return nil
	})
	group.Go(func() error {
		if s.RequirePasswordChanged(userModel, "") != nil {
			return nil
		}
		var err error
		environments, err = s.environmentLister.ListAccessibleEnvironments(groupCtx, ps, pagination.QueryParams{Limit: -1})
		if err != nil {
			return fmt.Errorf("failed to list environments: %w", err)
		}
		return nil
	})
	if err := group.Wait(); err != nil {
		return nil, err
	}
	return &types.SessionBootstrap{
		User:         currentUser,
		Version:      *versionInfo,
		Environments: environments,
	}, nil
}

func (s *AuthService) GetOidcConfigurationStatus(_ context.Context) (*types.OidcStatusInfo, error) {
	localSettings := s.settingsService.GetSettingsConfig()
	return &types.OidcStatusInfo{
		MergeAccounts:   localSettings.OidcMergeAccounts.IsTrue(),
		ProviderName:    localSettings.OidcProviderName.Value,
		ProviderLogoUrl: localSettings.OidcProviderLogoUrl.Value,
	}, nil
}

func (s *AuthService) IsOidcEnabled() bool {
	return s.settingsService.GetSettingsConfig().OidcEnabled.IsTrue()
}

func (s *AuthService) GetOidcConfig(ctx context.Context) (*settingsInternal.OidcConfig, error) {
	appSettings := s.settingsService.GetSettingsConfig()
	if !appSettings.OidcEnabled.IsTrue() || (appSettings.OidcClientId.Value == "" && appSettings.OidcIssuerUrl.Value == "") {
		return nil, ErrOidcAuthDisabled
	}

	return &settingsInternal.OidcConfig{
		ClientID:                    appSettings.OidcClientId.Value,
		ClientSecret:                appSettings.OidcClientSecret.Value,
		IssuerURL:                   appSettings.OidcIssuerUrl.Value,
		AuthorizationEndpoint:       appSettings.OidcAuthorizationEndpoint.Value,
		TokenEndpoint:               appSettings.OidcTokenEndpoint.Value,
		UserinfoEndpoint:            appSettings.OidcUserinfoEndpoint.Value,
		JwksURI:                     appSettings.OidcJwksEndpoint.Value,
		DeviceAuthorizationEndpoint: appSettings.OidcDeviceAuthorizationEndpoint.Value,
		Scopes:                      appSettings.OidcScopes.Value,
		GroupsClaim:                 appSettings.OidcGroupsClaim.Value,
		SkipTlsVerify:               appSettings.OidcSkipTlsVerify.IsTrue(),
	}, nil
}

func (s *AuthService) AuthenticateLocalPrimary(ctx context.Context, username, password string) (*userInternal.User, error) {
	localEnabled := s.settingsService.GetSettingsConfig().AuthLocalEnabled.IsTrue()
	if !localEnabled {
		return nil, ErrLocalAuthDisabled
	}

	localUser, err := s.userService.GetUserByUsername(ctx, username)
	if err != nil && !errors.Is(err, common.ErrUserNotFound) {
		return nil, err
	}
	if strings.Contains(username, "@") {
		emailUser, emailErr := s.userService.GetUserByEmail(ctx, username)
		switch {
		case errors.Is(emailErr, common.ErrAmbiguousUserEmail):
			slog.WarnContext(ctx, "Rejecting email login: multiple accounts share this email", "email", username)
			return nil, ErrInvalidCredentials
		case emailErr != nil && !errors.Is(emailErr, common.ErrUserNotFound):
			return nil, emailErr
		case emailErr == nil && localUser != nil && emailUser.ID != localUser.ID:
			slog.WarnContext(ctx, "Rejecting login: identifier matches one account's username and a different account's email", "identifier", username)
			return nil, ErrInvalidCredentials
		case emailErr == nil && localUser == nil:
			localUser = emailUser
		}
	}

	isServiceAccount := localUser != nil && localUser.IsServiceAccount
	localHash := kit.Ternary(localEnabled && !isServiceAccount, kit.FromPtr(localUser).PasswordHash, "")
	hashToVerify := localHash
	if hashToVerify == "" {
		var dummyErr error
		hashToVerify, dummyErr = s.dummyPasswordHash(ctx)
		if dummyErr != nil {
			return nil, dummyErr
		}
	}
	passwordErr := s.userService.ValidatePassword(ctx, hashToVerify, password)
	if passwordErr != nil || localHash == "" {
		return nil, ErrInvalidCredentials
	}
	if localUser.Disabled {
		return nil, common.ErrUserDisabled
	}

	userID := localUser.ID
	now := time.Now()
	localUser.LastLogin = &now
	s.runInBackground(ctx, "update_last_login", func(ctx context.Context) error {
		if touchErr := s.userService.TouchLastLogin(ctx, userID, now); touchErr != nil {
			return fmt.Errorf("failed to update user's last login time: %w", touchErr)
		}
		return nil
	})

	return localUser, nil
}

func (s *AuthService) CompleteLogin(ctx context.Context, localUser *userInternal.User, meta types.SessionMeta, source, mfaMethod string, eventMetadata ...database.JSON) (*TokenPair, error) {
	if localUser == nil {
		return nil, common.ErrUserNotFound
	}
	if localUser.Disabled {
		return nil, common.ErrUserDisabled
	}
	if localUser.IsServiceAccount {
		return nil, ErrInvalidCredentials
	}
	source = cmp.Or(strings.TrimSpace(source), sessionInternal.UserSessionSourceLocal)
	mfaMethod = strings.TrimSpace(mfaMethod)
	sessionMeta := types.SessionMeta{
		UserAgent:     meta.UserAgent,
		IPAddress:     meta.IPAddress,
		Source:        source,
		MFAMethod:     mfaMethod,
		MFAVerifiedAt: cmp.Or(meta.MFAVerifiedAt, kit.Ternary(mfaMethod != "", new(time.Now()), nil)),
	}

	localSession, refreshJTI, err := s.sessionService.CreateSession(ctx, localUser.ID, time.Now().Add(s.refreshExpiry), sessionMeta)
	if err != nil {
		return nil, err
	}
	tokenPair, err := s.buildTokenPair(ctx, localUser, localSession, refreshJTI)
	if err != nil {
		return nil, err
	}

	metadata := database.JSON{"action": "login", "method": source}
	if len(eventMetadata) > 0 {
		maps.Copy(metadata, eventMetadata[0])
	}
	if mfaMethod != "" {
		metadata["mfa"] = mfaMethod
	}
	logUserID := localUser.ID
	logUsername := localUser.Username
	s.runInBackground(ctx, "log_user_login", func(ctx context.Context) error {
		return s.eventService.LogUserEvent(ctx, eventInternal.EventTypeUserLogin, logUserID, logUsername, metadata)
	})

	return tokenPair, nil
}

func (s *AuthService) Login(ctx context.Context, username, password string, meta types.SessionMeta) (*userInternal.User, *TokenPair, error) {
	localUser, err := s.AuthenticateLocalPrimary(ctx, username, password)
	if err != nil {
		return nil, nil, err
	}
	tokenPair, err := s.CompleteLogin(ctx, localUser, meta, sessionInternal.UserSessionSourceLocal, "")
	if err != nil {
		return nil, nil, err
	}
	return localUser, tokenPair, nil
}

func (s *AuthService) LogLogout(ctx context.Context, localUser *userInternal.User) {
	if localUser == nil {
		return
	}

	metadata := database.JSON{
		"action": "logout",
	}

	userID := localUser.ID
	username := localUser.Username
	s.runInBackground(ctx, "log_user_logout", func(ctx context.Context) error {
		return s.eventService.LogUserEvent(ctx, eventInternal.EventTypeUserLogout, userID, username, metadata)
	})
}

func (s *AuthService) WithSigningKey(key *mldsa.PrivateKey) *AuthService {
	s.signingKey = key
	return s
}

func (s *AuthService) loadSigningKey(ctx context.Context) (*mldsa.PrivateKey, error) {
	s.signingKeyMu.Lock()
	defer s.signingKeyMu.Unlock()
	if s.signingKey != nil {
		return s.signingKey, nil
	}
	key, err := s.settingsService.EnsureJwtSigningKey(ctx)
	if err != nil {
		return nil, err
	}
	s.signingKey = key
	return key, nil
}

func (s *AuthService) loadBrowserSigningKey(ctx context.Context) ([]byte, error) {
	s.signingKeyMu.Lock()
	defer s.signingKeyMu.Unlock()
	if len(s.browserSigningKey) == browserSessionSigningKeySize {
		return s.browserSigningKey, nil
	}
	key, err := s.settingsService.EnsureBrowserSessionSigningKey(ctx)
	if err != nil {
		return nil, err
	}
	if len(key) != browserSessionSigningKeySize {
		return nil, common.Classify(common.ErrUnavailable, errors.New("browser session signing key has invalid length"))
	}
	s.browserSigningKey = key
	return key, nil
}

func (s *AuthService) parseAnyRefreshToken(ctx context.Context, refreshToken string) (*refreshTokenClaims, error) {
	if algorithm, _ := signedTokenAlgorithm(refreshToken); algorithm == jwa.HS512().String() {
		browserKey, err := s.loadBrowserSigningKey(ctx)
		if err != nil {
			return nil, err
		}
		return parseRefreshToken(ctx, refreshToken, browserRefreshSubject, jwt.WithKey(jwa.HS512(), browserKey))
	}
	signingKey, err := s.loadSigningKey(ctx)
	if err != nil {
		return nil, err
	}
	return parseRefreshToken(ctx, refreshToken, refreshTokenSubject, jwt.WithKey(jwa.MLDSA87(), signingKey.PublicKey()))
}

func (s *AuthService) RefreshToken(ctx context.Context, refreshToken string, meta types.SessionMeta) (*TokenPair, error) {
	claims, err := s.parseAnyRefreshToken(ctx, refreshToken)
	if err != nil {
		return nil, err
	}

	if claims.AppVersion != "" && claims.AppVersion != config.Version {
		slog.InfoContext(ctx, "Refresh token version mismatch — rotating to current version", "tokenVersion", claims.AppVersion, "currentVersion", config.Version)
	}

	userSession, err := s.sessionService.GetSessionByID(ctx, claims.SessionID)
	if err != nil {
		return nil, err
	}
	if userSession.UserID != claims.UserID {
		return nil, common.ErrInvalidToken
	}
	if validateActiveErr := sessionInternal.ValidateActive(userSession); validateActiveErr != nil {
		return nil, validateActiveErr
	}

	localUser, err := s.userService.GetUserByID(ctx, claims.UserID)
	if err != nil {
		return nil, err
	}
	if localUser.Disabled || localUser.IsServiceAccount {
		return nil, common.ErrInvalidToken
	}

	rotatedSession, refreshJTI, err := s.sessionService.RotateRefreshToken(ctx, claims.SessionID, claims.ID, meta)
	if err != nil {
		return nil, err
	}

	return s.buildTokenPair(ctx, localUser, rotatedSession, refreshJTI)
}

func (s *AuthService) VerifyToken(ctx context.Context, accessToken string) (*userInternal.User, string, string, error) {
	tokenHash := kit.SHA256Hex(accessToken)
	if localUser, sessionID, sessionSource, ok := s.tokens.lookup(tokenHash); ok {
		return localUser, sessionID, sessionSource, nil
	}
	signingKey, err := s.loadSigningKey(ctx)
	if err != nil {
		return nil, "", "", err
	}
	claims, err := parseAccessToken(ctx, accessToken, signingKey.PublicKey())
	if err != nil {
		return nil, "", "", err
	}
	return s.verifyTokenClaims(ctx, tokenHash, claims)
}

func (s *AuthService) VerifyBrowserToken(ctx context.Context, browserToken string) (*userInternal.User, string, string, error) {
	tokenHash := "browser:" + kit.SHA256Hex(browserToken)
	if localUser, sessionID, sessionSource, ok := s.tokens.lookup(tokenHash); ok {
		return localUser, sessionID, sessionSource, nil
	}
	algorithm, ok := signedTokenAlgorithm(browserToken)
	if !ok {
		return nil, "", "", common.ErrInvalidToken
	}
	switch algorithm {
	case jwa.HS512().String():
		key, err := s.loadBrowserSigningKey(ctx)
		if err != nil {
			return nil, "", "", err
		}
		claims, err := parseBrowserToken(ctx, browserToken, key)
		if err != nil {
			return nil, "", "", err
		}
		return s.verifyTokenClaims(ctx, tokenHash, claims)
	case jwa.MLDSA87().String():
		return s.VerifyToken(ctx, browserToken)
	default:
		return nil, "", "", common.ErrInvalidToken
	}
}

func (s *AuthService) verifyTokenClaims(ctx context.Context, tokenHash string, claims *accessTokenClaims) (*userInternal.User, string, string, error) {
	gen := s.tokens.gen.Load()
	if claims.AppVersion != "" && claims.AppVersion != config.Version {
		slog.InfoContext(ctx, "Token version mismatch detected", "tokenVersion", claims.AppVersion, "currentVersion", config.Version, "user", claims.Username)
		return nil, "", "", common.ErrTokenVersionMismatch
	}

	dbUser, err := s.userService.GetUserByID(ctx, claims.UserID)
	if err != nil {
		return nil, "", "", kit.Ternary[error](errors.Is(err, common.ErrUserNotFound), common.ErrInvalidToken, err)
	}
	if dbUser.Disabled {
		return nil, "", "", common.ErrInvalidToken
	}

	userSession, err := s.sessionService.GetSessionByID(ctx, claims.SessionID)
	if err != nil {
		return nil, "", "", err
	}
	if userSession.UserID != dbUser.ID {
		return nil, "", "", common.ErrInvalidToken
	}
	if validateActiveErr := sessionInternal.ValidateActive(userSession); validateActiveErr != nil {
		return nil, "", "", validateActiveErr
	}

	s.tokens.store(gen, tokenHash, verifiedTokenEntry{
		User:             *dbUser,
		SessionID:        userSession.ID,
		SessionSource:    userSession.Source,
		TokenExpiresAt:   claims.ExpiresAt,
		SessionExpiresAt: userSession.ExpiresAt,
	})

	return dbUser, userSession.ID, userSession.Source, nil
}

// CheckSessionActive fails once the session is revoked or expired, or its user is disabled or deleted.
func (s *AuthService) CheckSessionActive(ctx context.Context, userID, sessionID string) error {
	localUser, err := s.userService.GetUserByID(ctx, userID)
	if err != nil {
		return err
	}
	if localUser.Disabled {
		return common.ErrUserDisabled
	}
	userSession, err := s.sessionService.GetSessionByID(ctx, sessionID)
	if err != nil {
		return err
	}
	return sessionInternal.ValidateActive(userSession)
}

func (s *AuthService) RequirePasswordChanged(localUser *userInternal.User, operationID string) error {
	if !localUser.RequiresPasswordChange || slices.Contains(passwordChangeAllowedOperations, operationID) {
		return nil
	}
	return ErrPasswordChangeRequired
}

func (s *AuthService) ChangePassword(ctx context.Context, req ChangePasswordRequest) error {
	localUser, err := s.userService.GetUserByID(ctx, req.UserID)
	if err != nil {
		return err
	}

	if localUser.IsServiceAccount {
		return userInternal.ErrServiceAccountPassword
	}
	if localUser.PasswordHash != "" {
		if validatePasswordErr := s.userService.ValidatePassword(ctx, localUser.PasswordHash, req.CurrentPassword); validatePasswordErr != nil {
			return ErrInvalidCredentials
		}
	}

	if validatePasswordPolicyErr := s.settingsService.GetSettingsConfig().PasswordPolicy().Validate(req.NewPassword); validatePasswordPolicyErr != nil {
		return common.Classify(common.ErrValidation, &types.FieldError{Field: "newPassword", Err: validatePasswordPolicyErr})
	}

	if _, err = s.userService.SetPasswordAndRevokeSessionsExcept(ctx, localUser, req.NewPassword, req.CurrentSessionID, nil); err != nil {
		return err
	}
	// The current session's cached user still carries the old password flags.
	s.tokens.InvalidateUser(req.UserID)
	return nil
}

func (s *AuthService) RevokeSession(ctx context.Context, sessionID string) error {
	if err := s.sessionService.RevokeSession(ctx, sessionID); err != nil {
		return err
	}
	s.tokens.invalidate(func(entry verifiedTokenEntry) bool { return entry.SessionID == sessionID })
	return nil
}

func (s *AuthService) RevokeSessionByRefreshToken(ctx context.Context, refreshToken string) error {
	claims, err := s.parseAnyRefreshToken(ctx, refreshToken)
	if err != nil {
		return err
	}
	return s.RevokeSession(ctx, claims.SessionID)
}

func (s *AuthService) LogoutAllOtherSessions(ctx context.Context, userID, currentSessionID string) error {
	if err := s.sessionService.RevokeAllUserSessionsExcept(ctx, userID, currentSessionID); err != nil {
		return err
	}
	s.tokens.invalidate(func(entry verifiedTokenEntry) bool {
		return entry.User.ID == userID && entry.SessionID != currentSessionID
	})
	return nil
}

func signSessionJWT(jwtID, subject, userID, sessionID string, issuedAt, expiresAt time.Time, extra map[string]any, signOption jwt.SignOption) (string, error) {
	builder := jwt.NewBuilder().
		JwtID(jwtID).
		Subject(subject).
		IssuedAt(issuedAt).
		Expiration(expiresAt).
		Claim(claimSessionID, sessionID).
		Claim(claimUserID, userID)
	for key, val := range extra {
		builder.Claim(key, val)
	}
	if config.Version != "" {
		builder.Claim(claimAppVersion, config.Version)
	}
	token, err := builder.Build()
	if err != nil {
		return "", err
	}
	signed, err := jwt.Sign(token, signOption)
	if err != nil {
		return "", err
	}
	return string(signed), nil
}

func userIdentityClaims(localUser *userInternal.User) map[string]any {
	claims := map[string]any{}
	if localUser.Username != "" {
		claims[claimUsername] = localUser.Username
	}
	if email := kit.FromPtr(localUser.Email); email != "" {
		claims[claimEmail] = email
	}
	if displayName := kit.FromPtr(localUser.DisplayName); displayName != "" {
		claims[claimDisplayName] = displayName
	}
	return claims
}

func (s *AuthService) buildTokenPair(ctx context.Context, localUser *userInternal.User, localSession *sessionInternal.UserSession, refreshJTI string) (*TokenPair, error) {
	minutes := s.settingsService.GetSettingsConfig().AuthSessionTimeout.AsInt()
	sessionTimeout := kit.Ternary(minutes <= 0, 60, min(max(minutes, 15), 525600))
	now := time.Now()
	accessTokenExpiry := now.Add(time.Duration(sessionTimeout) * time.Minute)

	signingKey, err := s.loadSigningKey(ctx)
	if err != nil {
		return nil, err
	}
	mldsaOpt := jwt.WithKey(jwa.MLDSA87(), signingKey)

	accessToken, err := signSessionJWT(localUser.ID, accessTokenSubject, localUser.ID, localSession.ID, now, accessTokenExpiry, userIdentityClaims(localUser), mldsaOpt)
	if err != nil {
		return nil, err
	}
	refreshToken, err := signSessionJWT(refreshJTI, refreshTokenSubject, localUser.ID, localSession.ID, now, localSession.ExpiresAt, nil, mldsaOpt)
	if err != nil {
		return nil, err
	}

	browserSigningKey, err := s.loadBrowserSigningKey(ctx)
	if err != nil {
		return nil, err
	}
	hs512Opt := jwt.WithKey(jwa.HS512(), browserSigningKey)

	browserToken, err := signSessionJWT(uuid.New().String(), browserTokenSubject, localUser.ID, localSession.ID, now, accessTokenExpiry, nil, hs512Opt)
	if err != nil {
		return nil, err
	}
	browserRefresh, err := signSessionJWT(refreshJTI, browserRefreshSubject, localUser.ID, localSession.ID, now, localSession.ExpiresAt, nil, hs512Opt)
	if err != nil {
		return nil, err
	}

	return &TokenPair{
		AccessToken:      accessToken,
		BrowserToken:     browserToken,
		RefreshToken:     refreshToken,
		BrowserRefresh:   browserRefresh,
		ExpiresAt:        accessTokenExpiry,
		RefreshExpiresAt: localSession.ExpiresAt,
	}, nil
}

func (s *AuthService) runInBackground(ctx context.Context, name string, fn func(ctx context.Context) error) {
	bgCtx := context.WithoutCancel(ctx)

	go func() {
		defer func() {
			if panicErr := concurrency.PanicToError(recover()); panicErr != nil {
				slog.ErrorContext(bgCtx, "Unhandled error", "error", fmt.Errorf("Background task panicked: %w", panicErr), "task", name) //nolint:staticcheck // Preserve the existing error message.
			}
		}()

		taskCtx, cancel := context.WithTimeout(bgCtx, 1*time.Minute)
		defer cancel()

		if err := fn(taskCtx); err != nil {
			slog.ErrorContext(taskCtx, "Background task failed", "task", name, "error", err)
		}
	}()
}

func ClampFederatedTokenTTLSeconds(ttlSeconds int) int {
	if ttlSeconds <= 0 {
		return 900
	}
	if ttlSeconds < 60 {
		return 60
	}
	return kit.Ternary(ttlSeconds > 3600, 3600, ttlSeconds)
}
