package types

import (
	"time"
)

type (
	AuthLogin struct {
		Username string `json:"username" minLength:"1" maxLength:"255" doc:"Username of the user" example:"admin"`
		Password string `json:"password" writeOnly:"true" minLength:"1" doc:"Password of the user"`
	}

	AuthRefresh struct {
		RefreshToken string `json:"refreshToken,omitempty" writeOnly:"true" doc:"Refresh token used to obtain a new access token; browsers send it as a cookie instead"`
	}

	AuthLogout struct {
		RefreshToken string `json:"refreshToken,omitempty" writeOnly:"true" doc:"Refresh token whose session is revoked even when the access token has expired"`
	}

	PasswordChange struct {
		CurrentPassword string `json:"currentPassword,omitempty" writeOnly:"true" doc:"Current password of the user"`
		NewPassword     string `json:"newPassword" writeOnly:"true" minLength:"8" doc:"New password for the user"`
	}

	SessionMeta struct {
		MFAVerifiedAt *time.Time
		UserAgent     string
		IPAddress     string
		Source        string
		MFAMethod     string
	}

	AuthenticationStatus string

	MFAChallenge struct {
		ExpiresAt     time.Time `json:"expiresAt" doc:"MFA transaction expiration time"`
		Options       any       `json:"options" doc:"WebAuthn assertion options"`
		TransactionID string    `json:"transactionId" doc:"Opaque MFA transaction identifier"`
		Method        string    `json:"method" doc:"MFA method"`
	}

	AuthenticationResponse struct {
		ExpiresAt    *time.Time           `json:"expiresAt,omitempty" doc:"Expiration time of the access token"`
		User         *User                `json:"user,omitempty" doc:"Authenticated user information"`
		MFA          *MFAChallenge        `json:"mfa,omitempty" doc:"Pending MFA challenge"`
		Status       AuthenticationStatus `json:"status" doc:"Authentication state"`
		Token        string               `json:"token,omitempty" doc:"JWT access token"`
		RefreshToken string               `json:"refreshToken,omitempty" doc:"Refresh token for obtaining new access tokens"`
		Success      bool                 `json:"success" doc:"Whether the authentication request was accepted"`
	}

	TokenRefreshResponse struct {
		ExpiresAt    time.Time `json:"expiresAt" doc:"Expiration time of the new access token"`
		Token        string    `json:"token" doc:"New JWT access token"`
		RefreshToken string    `json:"refreshToken" doc:"New refresh token"`
	}

	// Password is intentionally excluded from this response.
	AutoLoginConfig struct {
		Username string `json:"username" doc:"Username for auto-login (only returned if enabled)"`
		Enabled  bool   `json:"enabled" doc:"Whether auto-login is enabled"`
	}

	SessionBootstrap struct {
		User         User                   `json:"user" doc:"Authenticated user"`
		Version      VersionInfo            `json:"version" doc:"Application version information"`
		Environments Paginated[Environment] `json:"environments" doc:"Environments the user can access"`
	}
)

const (
	AuthenticationStatusAuthenticated AuthenticationStatus = "authenticated"
	AuthenticationStatusMFARequired   AuthenticationStatus = "mfa_required"
)
