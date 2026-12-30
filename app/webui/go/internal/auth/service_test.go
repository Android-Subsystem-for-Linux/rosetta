package auth

import (
	"bytes"
	"context"
	"crypto/mldsa"
	"encoding/base64"
	"encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/go-openapi/testify/v2/assert"
	"github.com/go-openapi/testify/v2/require"
	"github.com/lestrrat-go/jwx/v4/jwa"
	"github.com/lestrrat-go/jwx/v4/jwt"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"

	mobyClient "github.com/moby/moby/client"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	roleInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/role"
	sessionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/session"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	versionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/version"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

func setupAuthServiceTestDB(t *testing.T) *database.DB {
	t.Helper()
	db, err := gorm.Open(sqlite.Open(":memory:"), &gorm.Config{})
	require.NoError(t, err)
	// Each pooled connection to a ":memory:" DSN gets its own empty database;
	// keep a single connection so every query sees the migrated schema.
	sqlDB, err := db.DB()
	require.NoError(t, err)
	t.Cleanup(func() { require.NoError(t, sqlDB.Close()) })
	sqlDB.SetMaxOpenConns(1)
	require.NoError(t, db.AutoMigrate(
		&settingsInternal.SettingVariable{},
		&userInternal.User{},
		&sessionInternal.UserSession{},
		&environmentInternal.Environment{},
		&roleInternal.Role{},
		&roleInternal.UserRoleAssignment{},
	))
	return &database.DB{DB: db}
}

func newAuthTestUserService(t *testing.T, db *database.DB) *userInternal.UserService {
	t.Helper()
	roles := roleInternal.NewRoleService(db)
	t.Cleanup(roles.Stop)
	users := userInternal.NewUserService(userInternal.UserServiceParams{
		DB:          db,
		RoleService: roles,
	})
	t.Cleanup(users.Stop)
	return users
}

func newSettingsServiceForAuthTest(t testing.TB, ctx context.Context, db *database.DB) (*settingsInternal.SettingsService, error) {
	t.Helper()
	settingsEnv, err := settingsInternal.LoadEnv()
	require.NoError(t, err)
	svc, err := settingsInternal.NewSettingsService(settingsInternal.SettingsServiceParams{
		Ctx:    ctx,
		DB:     db,
		Config: &config.Config{},
		Env:    settingsEnv,
	})
	if err == nil {
		t.Cleanup(func() { require.NoError(t, svc.Stop(context.WithoutCancel(t.Context()))) })
	}
	return svc, err
}

func newBootstrapTestVersionService(t *testing.T, _ *database.DB) *versionInternal.VersionService {
	t.Helper()
	server := httptest.NewServer(http.NotFoundHandler())
	t.Cleanup(server.Close)
	dockerClient, err := mobyClient.New(
		mobyClient.WithHost(server.URL),
		mobyClient.WithAPIVersion("1.41"),
	)
	require.NoError(t, err)
	t.Cleanup(func() {
		_ = dockerClient.Close()
	})
	return versionInternal.NewVersionService(versionInternal.VersionServiceParams{
		AppVersion: "1.2.3",
		Revision:   "revision",
	})
}

func newTestSigningKey() *mldsa.PrivateKey {
	key, err := mldsa.GenerateKey(mldsa.MLDSA87())
	if err != nil {
		panic(err)
	}
	return key
}

func newTestAuthService(t *testing.T) *AuthService {
	t.Helper()
	tokens := NewTokenCache()
	t.Cleanup(tokens.Stop)
	return &AuthService{
		signingKey:        newTestSigningKey(),
		browserSigningKey: bytes.Repeat([]byte{0x42}, browserSessionSigningKeySize),
		refreshExpiry:     24 * time.Hour,
		config:            &config.Config{},
		tokens:            tokens,
	}
}

func signLegacyToken(t testing.TB, key *mldsa.PrivateKey, claims map[string]any) string {
	t.Helper()
	header, err := json.Marshal(map[string]string{"alg": jwa.MLDSA87().String(), "typ": "JWT"})
	require.NoError(t, err)
	payload, err := json.Marshal(claims)
	require.NoError(t, err)
	signingInput := base64.RawURLEncoding.EncodeToString(header) + "." + base64.RawURLEncoding.EncodeToString(payload)
	signature, err := key.Sign(nil, []byte(signingInput), nil)
	require.NoError(t, err)
	return signingInput + "." + base64.RawURLEncoding.EncodeToString(signature)
}

func signJWXToken(t testing.TB, key *mldsa.PrivateKey, claims map[string]any) string {
	t.Helper()
	payload, err := json.Marshal(claims)
	require.NoError(t, err)
	token, err := jwt.ParseInsecure(payload)
	require.NoError(t, err)
	signed, err := jwt.Sign(token, jwt.WithKey(jwa.MLDSA87(), key))
	require.NoError(t, err)
	return string(signed)
}

func signUnsignedToken(t testing.TB, claims map[string]any) string {
	t.Helper()
	payload, err := json.Marshal(claims)
	require.NoError(t, err)
	token, err := jwt.ParseInsecure(payload)
	require.NoError(t, err)
	signed, err := jwt.Sign(token, jwt.WithInsecureNoSignature())
	require.NoError(t, err)
	return string(signed)
}

func makeAccessToken(t *testing.T, key *mldsa.PrivateKey, subject, id, username string, _ []string, email, displayName string, exp time.Time, sessionIDs ...string) string {
	t.Helper()
	sessionID := ""
	if len(sessionIDs) > 0 {
		sessionID = sessionIDs[0]
	}
	claims := map[string]any{
		"jti":          id,
		"sub":          subject,
		"iat":          time.Now().Unix(),
		"exp":          exp.Unix(),
		"sid":          sessionID,
		"user_id":      id,
		"username":     username,
		"email":        email,
		"display_name": displayName,
		"app_version":  config.Version,
	}
	return signLegacyToken(t, key, claims)
}

func makeRefreshToken(t *testing.T, key *mldsa.PrivateKey, id string, exp time.Time, userIDAndSessionID ...string) string {
	t.Helper()
	userID := id
	sessionID := ""
	if len(userIDAndSessionID) > 0 {
		userID = userIDAndSessionID[0]
	}
	if len(userIDAndSessionID) > 1 {
		sessionID = userIDAndSessionID[1]
	}
	claims := map[string]any{
		"jti":         id,
		"sub":         "refresh",
		"iat":         time.Now().Unix(),
		"exp":         exp.Unix(),
		"user_id":     userID,
		"sid":         sessionID,
		"app_version": config.Version,
	}
	return signLegacyToken(t, key, claims)
}

func createTestSession(t *testing.T, db *database.DB, userID string, expiresAt time.Time) (*sessionInternal.UserSession, string) {
	t.Helper()
	sessionSvc := sessionInternal.NewSessionService(db)
	localSession, refreshJTI, err := sessionSvc.CreateSession(t.Context(), userID, expiresAt, types.SessionMeta{
		UserAgent: "test-agent",
		IPAddress: "127.0.0.1",
	})
	require.NoError(t, err)
	return localSession, refreshJTI
}

func TestVerifyToken_ValidClaims(t *testing.T) {
	db := setupAuthServiceTestDB(t)
	userSvc := newAuthTestUserService(t, db)

	s := newTestAuthService(t)
	s.userService = userSvc
	s.sessionService = sessionInternal.NewSessionService(db)

	localUser := &userInternal.User{
		BaseModel:   database.BaseModel{ID: "u123"},
		Username:    "alice",
		Email:       new("a@example.com"),
		DisplayName: new("Alice"),
	}
	require.NoError(t, db.Create(localUser).Error)

	exp := time.Now().Add(5 * time.Minute)
	localSession, _ := createTestSession(t, db, "u123", exp)
	token := makeAccessToken(t, s.signingKey, "access", "u123", "alice", []string{"user", "admin"}, "a@example.com", "Alice", exp, localSession.ID)

	verifiedUser, _, _, err := s.VerifyToken(t.Context(), token)

	require.NoError(t, err,
		"VerifyToken error: %v", err)

	assert.Equal(t, "u123", verifiedUser.ID,
		"id %q", verifiedUser.ID)

	assert.Equal(t, "alice", verifiedUser.Username,
		"username %q", verifiedUser.Username)

	assert.False(t, verifiedUser.Email == nil || *verifiedUser.Email != "a@example.com",
		"email %v", verifiedUser.Email)

	assert.False(t, verifiedUser.DisplayName == nil || *verifiedUser.DisplayName != "Alice",
		"displayName %v", verifiedUser.DisplayName)
}

func TestVerifyToken_RejectsNonMLDSAAlg(t *testing.T) {
	s := newTestAuthService(t)
	exp := time.Now().Add(5 * time.Minute)
	payload, err := json.Marshal(map[string]any{
		"jti":         "u1",
		"sub":         "access",
		"iat":         time.Now().Unix(),
		"exp":         exp.Unix(),
		"user_id":     "u1",
		"username":    "bob",
		"app_version": config.Version,
	})
	require.NoError(t, err)
	parsed, err := jwt.ParseInsecure(payload)
	require.NoError(t, err)
	token, err := jwt.Sign(parsed, jwt.WithKey(jwa.HS512(), s.browserSigningKey))
	require.NoError(t, err)

	_, _, _, err = s.VerifyToken(t.Context(), string(token))

	assert.ErrorIs(t, err, common.ErrInvalidToken,
		"want common.ErrInvalidToken, got %v", err)
}

func TestVerifyToken_Expired(t *testing.T) {
	db := setupAuthServiceTestDB(t)
	userSvc := newAuthTestUserService(t, db)

	s := newTestAuthService(t)
	s.userService = userSvc
	s.sessionService = sessionInternal.NewSessionService(db)

	localUser := &userInternal.User{
		BaseModel: database.BaseModel{ID: "u1"},
		Username:  "bob",
	}
	require.NoError(t, db.Create(localUser).Error)

	exp := time.Now().Add(-1 * time.Minute)
	token := makeAccessToken(t, s.signingKey, "access", "u1", "bob", []string{"user"}, "", "", exp)

	_, _, _, err := s.VerifyToken(t.Context(), token)

	assert.ErrorIs(t, err, common.ErrExpiredToken,
		"want ErrExpiredToken, got %v", err)
}

func TestVerifyToken_InvalidSubject(t *testing.T) {
	s := newTestAuthService(t)
	exp := time.Now().Add(5 * time.Minute)
	token := makeAccessToken(t, s.signingKey, "refresh", "u1", "bob", []string{"user"}, "", "", exp)

	_, _, _, err := s.VerifyToken(t.Context(), token)
	require.ErrorIs(t, err, common.ErrTokenValidation)
}

func TestVerifyToken_InvalidSignature(t *testing.T) {
	s := newTestAuthService(t)
	exp := time.Now().Add(5 * time.Minute)
	otherKey := newTestSigningKey()

	token := makeAccessToken(t, otherKey, "access", "u1", "bob", []string{"user"}, "", "", exp)

	_, _, _, err := s.VerifyToken(t.Context(), token)

	assert.ErrorIs(t, err, common.ErrInvalidToken,
		"want common.ErrInvalidToken, got %v", err)
}

func TestVerifyToken_MissingUserID(t *testing.T) {
	s := newTestAuthService(t)
	exp := time.Now().Add(5 * time.Minute)
	token := makeAccessToken(t, s.signingKey, "access", "", "bob", []string{"user"}, "", "", exp)

	_, _, _, err := s.VerifyToken(t.Context(), token)
	require.ErrorIs(t, err, common.ErrTokenValidation)
}

func TestVerifyToken_VersionMismatch(t *testing.T) {
	s := newTestAuthService(t)
	exp := time.Now().Add(5 * time.Minute)

	oldVersion := config.Version
	config.Version = "1.0.0"
	token := makeAccessToken(t, s.signingKey, "access", "u1", "bob", []string{"user"}, "", "", exp, "session-version-mismatch")
	config.Version = "2.0.0"

	_, _, _, err := s.VerifyToken(t.Context(), token)

	assert.ErrorIs(t, err, common.ErrTokenVersionMismatch,
		"want ErrTokenVersionMismatch, got %v", err)

	config.Version = oldVersion
}

func TestRefreshToken_Valid(t *testing.T) {
	db := setupAuthServiceTestDB(t)
	userSvc := newAuthTestUserService(t, db)

	settingsSvc, err := newSettingsServiceForAuthTest(t, t.Context(), db)
	require.NoError(t, err)
	s := newTestAuthService(t)
	s.userService = userSvc
	s.settingsService = settingsSvc
	s.sessionService = sessionInternal.NewSessionService(db)

	localUser := &userInternal.User{
		BaseModel: database.BaseModel{ID: "u-refresh"},
		Username:  "refresh-user",
	}
	require.NoError(t, db.Create(localUser).Error)

	exp := time.Now().Add(5 * time.Minute)
	localSession, refreshJTI := createTestSession(t, db, "u-refresh", exp)
	token := makeRefreshToken(t, s.signingKey, refreshJTI, exp, "u-refresh", localSession.ID)

	tokenPair, err := s.RefreshToken(t.Context(), token, types.SessionMeta{})
	require.NoError(t, err)
	require.NotNil(t, tokenPair)
	require.NotEmpty(t, tokenPair.AccessToken)
	require.NotEmpty(t, tokenPair.BrowserToken)
	require.NotEmpty(t, tokenPair.RefreshToken)
	require.Less(t, len(tokenPair.BrowserToken), 1024)

	accessAlgorithm, ok := signedTokenAlgorithm(tokenPair.AccessToken)
	require.True(t, ok)
	require.Equal(t, jwa.MLDSA87().String(), accessAlgorithm)
	browserAlgorithm, ok := signedTokenAlgorithm(tokenPair.BrowserToken)
	require.True(t, ok)
	require.Equal(t, jwa.HS512().String(), browserAlgorithm)
	refreshAlgorithm, ok := signedTokenAlgorithm(tokenPair.RefreshToken)
	require.True(t, ok)
	require.Equal(t, jwa.MLDSA87().String(), refreshAlgorithm)
}

func TestRefreshToken_VersionMismatchRotates(t *testing.T) {
	db := setupAuthServiceTestDB(t)
	userSvc := newAuthTestUserService(t, db)

	settingsSvc, err := newSettingsServiceForAuthTest(t, t.Context(), db)
	require.NoError(t, err)
	s := newTestAuthService(t)
	s.userService = userSvc
	s.settingsService = settingsSvc
	s.sessionService = sessionInternal.NewSessionService(db)

	localUser := &userInternal.User{
		BaseModel: database.BaseModel{ID: "u-versionmismatch"},
		Username:  "versionmismatch-user",
	}
	require.NoError(t, db.Create(localUser).Error)

	exp := time.Now().Add(5 * time.Minute)
	localSession, refreshJTI := createTestSession(t, db, localUser.ID, exp)

	oldVersion := config.Version
	t.Cleanup(func() { config.Version = oldVersion })
	config.Version = "1.0.0"
	token := makeRefreshToken(t, s.signingKey, refreshJTI, exp, localUser.ID, localSession.ID)
	config.Version = "2.0.0"

	tokenPair, err := s.RefreshToken(t.Context(), token, types.SessionMeta{})
	require.NoError(t, err)
	require.NotNil(t, tokenPair)
	require.NotEmpty(t, tokenPair.AccessToken)
	require.NotEmpty(t, tokenPair.RefreshToken)

	parsedAccess, err := jwt.ParseString(tokenPair.AccessToken, jwt.WithKey(jwa.MLDSA87(), s.signingKey.PublicKey()))
	require.NoError(t, err)
	accessVersion, err := jwt.Get[string](parsedAccess, claimAppVersion)
	require.NoError(t, err)
	require.Equal(t, "2.0.0", accessVersion)

	parsedBrowser, err := jwt.ParseString(tokenPair.BrowserToken, jwt.WithKey(jwa.HS512(), s.browserSigningKey))
	require.NoError(t, err)
	browserSubject, ok := parsedBrowser.Subject()
	require.True(t, ok)
	require.Equal(t, browserTokenSubject, browserSubject)
	browserSessionID, err := jwt.Get[string](parsedBrowser, claimSessionID)
	require.NoError(t, err)
	require.Equal(t, localSession.ID, browserSessionID)
	browserUserID, err := jwt.Get[string](parsedBrowser, claimUserID)
	require.NoError(t, err)
	require.Equal(t, localUser.ID, browserUserID)
	browserVersion, err := jwt.Get[string](parsedBrowser, claimAppVersion)
	require.NoError(t, err)
	require.Equal(t, "2.0.0", browserVersion)

	parsedRefresh, err := jwt.ParseString(tokenPair.RefreshToken, jwt.WithKey(jwa.MLDSA87(), s.signingKey.PublicKey()))
	require.NoError(t, err)
	refreshVersion, err := jwt.Get[string](parsedRefresh, claimAppVersion)
	require.NoError(t, err)
	require.Equal(t, "2.0.0", refreshVersion)
}

func TestVerifyToken_RejectsRevokedSession(t *testing.T) {
	db := setupAuthServiceTestDB(t)
	userSvc := newAuthTestUserService(t, db)

	s := newTestAuthService(t)
	s.userService = userSvc
	s.sessionService = sessionInternal.NewSessionService(db)

	localUser := &userInternal.User{
		BaseModel: database.BaseModel{ID: "u-revoked"},
		Username:  "revoked-user",
	}
	require.NoError(t, db.Create(localUser).Error)

	exp := time.Now().Add(5 * time.Minute)
	localSession, _ := createTestSession(t, db, localUser.ID, exp)
	token := makeAccessToken(t, s.signingKey, "access", localUser.ID, localUser.Username, []string{"user"}, "", "", exp, localSession.ID)
	browser, err := jwt.NewBuilder().
		JwtID("revoked-browser-token").
		Subject(browserTokenSubject).
		IssuedAt(time.Now()).
		Expiration(exp).
		Claim(claimSessionID, localSession.ID).
		Claim(claimUserID, localUser.ID).
		Build()
	require.NoError(t, err)
	browserToken, err := jwt.Sign(browser, jwt.WithKey(jwa.HS512(), s.browserSigningKey))
	require.NoError(t, err)
	require.NoError(t, s.RevokeSession(t.Context(), localSession.ID))

	_, _, _, err = s.VerifyToken(t.Context(), token)
	require.ErrorIs(t, err, common.ErrSessionRevoked)
	_, _, _, err = s.VerifyBrowserToken(t.Context(), string(browserToken))
	require.ErrorIs(t, err, common.ErrSessionRevoked)
}

func TestVerifyToken_RejectsMissingSessionID(t *testing.T) {
	db := setupAuthServiceTestDB(t)
	userSvc := newAuthTestUserService(t, db)

	s := newTestAuthService(t)
	s.userService = userSvc
	s.sessionService = sessionInternal.NewSessionService(db)

	localUser := &userInternal.User{
		BaseModel: database.BaseModel{ID: "u-no-sid"},
		Username:  "no-sid-user",
	}
	require.NoError(t, db.Create(localUser).Error)

	token := makeAccessToken(t, s.signingKey, "access", localUser.ID, localUser.Username, []string{"user"}, "", "", time.Now().Add(5*time.Minute))

	_, _, _, err := s.VerifyToken(t.Context(), token)
	require.ErrorIs(t, err, common.ErrTokenValidation)
}

func TestRevokeSessionThenVerifyTokenFails(t *testing.T) {
	db := setupAuthServiceTestDB(t)
	userSvc := newAuthTestUserService(t, db)

	s := newTestAuthService(t)
	s.userService = userSvc
	s.sessionService = sessionInternal.NewSessionService(db)

	localUser := &userInternal.User{
		BaseModel: database.BaseModel{ID: "u-logout"},
		Username:  "logout-user",
	}
	require.NoError(t, db.Create(localUser).Error)

	exp := time.Now().Add(5 * time.Minute)
	localSession, _ := createTestSession(t, db, localUser.ID, exp)
	token := makeAccessToken(t, s.signingKey, "access", localUser.ID, localUser.Username, []string{"user"}, "", "", exp, localSession.ID)
	require.NoError(t, s.RevokeSession(t.Context(), localSession.ID))

	_, _, _, err := s.VerifyToken(t.Context(), token)
	require.ErrorIs(t, err, common.ErrSessionRevoked)
}

func TestVerifyToken_RejectsRevokedCachedSession(t *testing.T) {
	db := setupAuthServiceTestDB(t)
	userSvc := newAuthTestUserService(t, db)

	s := newTestAuthService(t)
	s.userService = userSvc
	s.sessionService = sessionInternal.NewSessionService(db)

	localUser := &userInternal.User{
		BaseModel: database.BaseModel{ID: "u-cached-revoked"},
		Username:  "cached-revoked-user",
	}
	require.NoError(t, db.Create(localUser).Error)

	exp := time.Now().Add(5 * time.Minute)
	sessionRecord, _ := createTestSession(t, db, localUser.ID, exp)
	token := makeAccessToken(t, s.signingKey, "access", localUser.ID, localUser.Username, []string{"user"}, "", "", exp, sessionRecord.ID)

	_, _, _, err := s.VerifyToken(t.Context(), token)
	require.NoError(t, err)
	require.NoError(t, s.RevokeSession(t.Context(), sessionRecord.ID))

	_, _, _, err = s.VerifyToken(t.Context(), token)
	require.ErrorIs(t, err, common.ErrSessionRevoked, "expected cached access token to be rejected after revocation, got %v", err)
}

func TestRefreshToken_RotatesJTI(t *testing.T) {
	db := setupAuthServiceTestDB(t)
	userSvc := newAuthTestUserService(t, db)

	settingsSvc, err := newSettingsServiceForAuthTest(t, t.Context(), db)
	require.NoError(t, err)
	s := newTestAuthService(t)
	s.userService = userSvc
	s.settingsService = settingsSvc
	s.sessionService = sessionInternal.NewSessionService(db)

	localUser := &userInternal.User{
		BaseModel: database.BaseModel{ID: "u-rotate"},
		Username:  "rotate-user",
	}
	require.NoError(t, db.Create(localUser).Error)

	exp := time.Now().Add(5 * time.Minute)
	localSession, refreshJTI := createTestSession(t, db, localUser.ID, exp)
	token := makeRefreshToken(t, s.signingKey, refreshJTI, exp, localUser.ID, localSession.ID)

	tokenPair, err := s.RefreshToken(t.Context(), token, types.SessionMeta{})
	require.NoError(t, err)
	require.NotEmpty(t, tokenPair.RefreshToken)

	_, err = s.RefreshToken(t.Context(), token, types.SessionMeta{})
	require.ErrorIs(t, err, common.ErrInvalidToken)
}

func TestRefreshToken_AcceptsBrowserRefreshToken(t *testing.T) {
	db := setupAuthServiceTestDB(t)
	userSvc := newAuthTestUserService(t, db)

	settingsSvc, err := newSettingsServiceForAuthTest(t, t.Context(), db)
	require.NoError(t, err)
	s := newTestAuthService(t)
	s.userService = userSvc
	s.settingsService = settingsSvc
	s.sessionService = sessionInternal.NewSessionService(db)

	localUser := &userInternal.User{
		BaseModel: database.BaseModel{ID: "u-browser-refresh"},
		Username:  "browser-refresh-user",
	}
	require.NoError(t, db.Create(localUser).Error)

	exp := time.Now().Add(5 * time.Minute)
	localSession, refreshJTI := createTestSession(t, db, localUser.ID, exp)
	first, err := s.RefreshToken(t.Context(), makeRefreshToken(t, s.signingKey, refreshJTI, exp, localUser.ID, localSession.ID), types.SessionMeta{})
	require.NoError(t, err)
	require.NotEmpty(t, first.BrowserRefresh)
	require.Less(t, len(first.BrowserRefresh), 4096)
	require.WithinDuration(t, exp, first.RefreshExpiresAt, time.Second)

	second, err := s.RefreshToken(t.Context(), first.BrowserRefresh, types.SessionMeta{})
	require.NoError(t, err)

	_, err = s.RefreshToken(t.Context(), first.RefreshToken, types.SessionMeta{})
	require.ErrorIs(t, err, common.ErrInvalidToken)
	_, err = s.RefreshToken(t.Context(), first.BrowserRefresh, types.SessionMeta{})
	require.ErrorIs(t, err, common.ErrInvalidToken)

	require.NoError(t, s.RevokeSession(t.Context(), localSession.ID))
	_, err = s.RefreshToken(t.Context(), second.BrowserRefresh, types.SessionMeta{})
	require.ErrorIs(t, err, common.ErrSessionRevoked)
}

func TestRefreshToken_RejectsRevokedSession(t *testing.T) {
	db := setupAuthServiceTestDB(t)
	userSvc := newAuthTestUserService(t, db)

	settingsSvc, err := newSettingsServiceForAuthTest(t, t.Context(), db)
	require.NoError(t, err)
	s := newTestAuthService(t)
	s.userService = userSvc
	s.settingsService = settingsSvc
	s.sessionService = sessionInternal.NewSessionService(db)

	localUser := &userInternal.User{
		BaseModel: database.BaseModel{ID: "u-refresh-revoked"},
		Username:  "refresh-revoked-user",
	}
	require.NoError(t, db.Create(localUser).Error)

	exp := time.Now().Add(5 * time.Minute)
	localSession, refreshJTI := createTestSession(t, db, localUser.ID, exp)
	require.NoError(t, s.RevokeSession(t.Context(), localSession.ID))
	token := makeRefreshToken(t, s.signingKey, refreshJTI, exp, localUser.ID, localSession.ID)

	_, err = s.RefreshToken(t.Context(), token, types.SessionMeta{})
	require.ErrorIs(t, err, common.ErrSessionRevoked)
}

func TestRequirePasswordChanged(t *testing.T) {
	s := newTestAuthService(t)
	tests := []struct {
		wantErr     error
		user        *userInternal.User
		name        string
		operationID string
	}{
		{name: "flagged user reads own identity", user: &userInternal.User{RequiresPasswordChange: true}, operationID: "get-current-user"},
		{name: "flagged user loads bootstrap", user: &userInternal.User{RequiresPasswordChange: true}, operationID: "get-session-bootstrap"},
		{name: "flagged user reads permissions manifest", user: &userInternal.User{RequiresPasswordChange: true}, operationID: "get-permissions-manifest"},
		{name: "flagged user on other operation", user: &userInternal.User{RequiresPasswordChange: true}, operationID: "list-containers", wantErr: common.ErrForbidden},
		{name: "flagged user on echo route", user: &userInternal.User{RequiresPasswordChange: true}, wantErr: common.ErrForbidden},
		{name: "unflagged user on other operation", user: &userInternal.User{}, operationID: "list-containers"},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			err := s.RequirePasswordChanged(tt.user, tt.operationID)
			if tt.wantErr == nil {
				require.NoError(t, err)
				return
			}
			require.ErrorIs(t, err, tt.wantErr)
			require.ErrorIs(t, err, ErrPasswordChangeRequired)
		})
	}
}

func TestRefreshToken_RejectsNonHMACAlg(t *testing.T) {
	s := newTestAuthService(t)
	exp := time.Now().Add(5 * time.Minute)
	token := signUnsignedToken(t, map[string]any{
		"jti": "u1",
		"sub": "refresh",
		"iat": time.Now().Unix(),
		"exp": exp.Unix(),
	})

	_, err := s.RefreshToken(t.Context(), token, types.SessionMeta{})

	assert.ErrorIs(t, err, common.ErrInvalidToken,
		"want common.ErrInvalidToken, got %v", err)
}

func TestGetSessionBootstrap(t *testing.T) {
	tests := []struct {
		name    string
		ps      *authz.PermissionSet
		wantEnv []string
	}{
		{
			name:    "global list permission returns every environment",
			ps:      &authz.PermissionSet{Global: map[string]struct{}{authz.PermEnvironmentsList: {}}},
			wantEnv: []string{"env-a", "env-b"},
		},
		{
			name:    "environment grants restrict the list",
			ps:      &authz.PermissionSet{PerEnv: map[string]map[string]struct{}{"env-b": {authz.PermEnvironmentsList: {}}}},
			wantEnv: []string{"env-b"},
		},
		{
			name:    "missing permissions return no environments",
			wantEnv: []string{},
		},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			db := setupAuthServiceTestDB(t)
			userSvc := newAuthTestUserService(t, db)

			require.NoError(t, db.Create(&userInternal.User{
				BaseModel: database.BaseModel{ID: "u-bootstrap"},
				Username:  "bootstrap",
			}).Error)
			require.NoError(t, db.Create(&[]environmentInternal.Environment{
				{ID: "env-a", Name: "A", Enabled: true},
				{ID: "env-b", Name: "B", Enabled: true},
			}).Error)
			s := &AuthService{
				userService: userSvc,
				environmentLister: environmentInternal.NewLister(environmentInternal.ListerParams{
					DB:     db,
					Config: &config.Config{LocalDockerEnabled: true},
				}),
				versionService: newBootstrapTestVersionService(t, db),
			}

			bootstrap, err := s.GetSessionBootstrap(t.Context(), "u-bootstrap", tt.ps)

			require.NoError(t, err)
			assert.Equal(t, "u-bootstrap", bootstrap.User.ID)
			assert.Equal(t, "v1.2.3", bootstrap.Version.CurrentVersion)
			assert.True(t, bootstrap.Environments.Success)
			envIDs := make([]string, 0, len(bootstrap.Environments.Data))
			for _, env := range bootstrap.Environments.Data {
				envIDs = append(envIDs, env.ID)
			}
			assert.ElementsMatch(t, tt.wantEnv, envIDs)
		})
	}

	t.Run("unknown user fails", func(t *testing.T) {
		db := setupAuthServiceTestDB(t)
		s := &AuthService{
			userService: newAuthTestUserService(t, db),

			environmentLister: environmentInternal.NewLister(environmentInternal.ListerParams{
				DB:     db,
				Config: &config.Config{LocalDockerEnabled: true},
			}),
			versionService: newBootstrapTestVersionService(t, db),
		}

		_, err := s.GetSessionBootstrap(t.Context(), "missing", nil)

		require.Error(t, err)
	})
}

func TestCheckSessionActive(t *testing.T) {
	db := setupAuthServiceTestDB(t)
	s := &AuthService{
		userService:    newAuthTestUserService(t, db),
		sessionService: sessionInternal.NewSessionService(db),
		tokens:         NewTokenCache(),
	}
	t.Cleanup(s.tokens.Stop)
	require.NoError(t, db.Create(&userInternal.User{ID: "u-live", Username: "live"}).Error)
	exp := time.Now().Add(5 * time.Minute)
	revoked, _ := createTestSession(t, db, "u-live", exp)
	kept, _ := createTestSession(t, db, "u-live", exp)

	require.NoError(t, s.CheckSessionActive(t.Context(), "u-live", revoked.ID))
	require.NoError(t, s.RevokeSession(t.Context(), revoked.ID))
	require.ErrorIs(t, s.CheckSessionActive(t.Context(), "u-live", revoked.ID), common.ErrSessionRevoked)

	require.NoError(t, s.CheckSessionActive(t.Context(), "u-live", kept.ID))
	require.NoError(t, db.Model(&userInternal.User{}).Where("id = ?", "u-live").Update("disabled", true).Error)
	require.ErrorIs(t, s.CheckSessionActive(t.Context(), "u-live", kept.ID), common.ErrUserDisabled)
}

func TestVerifyToken_RejectsDisabledUser(t *testing.T) {
	db := setupAuthServiceTestDB(t)
	userSvc := newAuthTestUserService(t, db)

	s := newTestAuthService(t)
	s.userService = userSvc
	s.sessionService = sessionInternal.NewSessionService(db)
	require.NoError(t, db.Create(&userInternal.User{ID: "u-off", Username: "off", Disabled: true}).Error)

	exp := time.Now().Add(5 * time.Minute)
	localSession, refreshJTI := createTestSession(t, db, "u-off", exp)
	token := makeAccessToken(t, s.signingKey, "access", "u-off", "off", nil, "", "", exp, localSession.ID)

	_, _, _, err := s.VerifyToken(t.Context(), token)
	require.ErrorIs(t, err, common.ErrInvalidToken)

	_, err = s.RefreshToken(t.Context(), makeRefreshToken(t, s.signingKey, refreshJTI, exp, "u-off", localSession.ID), types.SessionMeta{})
	require.ErrorIs(t, err, common.ErrInvalidToken)
}
