// Package middleware provides HTTP and Huma middleware for auth, CORS, CSRF, rate limiting, and environment proxying.
package middleware

import (
	"context"
	"strings"

	"github.com/danielgtaylor/huma/v2"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/activity"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
)

type (
	ContextKey string
)

const (
	HeaderAgentToken                            = "X-Asl-Agent-Token" // #nosec G101: header name, not a credential
	HeaderAPIKey                                = "X-Api-Key"         // #nosec G101: header name, not a credential
	HeaderActivityBatchID                       = "X-Asl-Batch-Id"
	HeaderUpdateInitiatorID                     = "X-Asl-Update-Initiator-Id"
	HeaderUpdateInitiatorName                   = "X-Asl-Update-Initiator-Name"
	HeaderUpdateInitiatorDisplayName            = "X-Asl-Update-Initiator-Display-Name"
	HeaderForwardedPermissions                  = "X-Asl-Forwarded-Permissions"
	HeaderIconCatalog                           = "X-Asl-Icon-Catalog"
	ContextKeyAPIKeyID               ContextKey = "apiKeyID"
	ContextKeyUserID                 ContextKey = "userID"
	ContextKeyCurrentSessionID       ContextKey = "currentSessionID"
	ContextKeyCurrentSessionSource   ContextKey = "currentSessionSource"
	ContextKeyIsServiceAccount       ContextKey = "isServiceAccount"
	ContextKeyUserPermissions        ContextKey = "userPermissions"
	ContextKeyRemoteAddr             ContextKey = "remoteAddr"
	ContextKeyCurrentUser            ContextKey = "currentUser"
	ContextKeyAuthMethod             ContextKey = "authMethod"
	ContextKeyForwardPermissions     ContextKey = "forwardPermissions"
)

func GetUserIDFromContext(ctx context.Context) (string, bool) {
	userID, ok := ctx.Value(ContextKeyUserID).(string)
	return userID, ok
}

func GetCurrentSessionIDFromContext(ctx context.Context) (string, bool) {
	sessionID, ok := ctx.Value(ContextKeyCurrentSessionID).(string)
	return sessionID, ok
}

func GetCurrentSessionSourceFromContext(ctx context.Context) (string, bool) {
	source, ok := ctx.Value(ContextKeyCurrentSessionSource).(string)
	return source, ok
}

func IsServiceAccountFromContext(ctx context.Context) bool {
	isServiceAccount, _ := ctx.Value(ContextKeyIsServiceAccount).(bool)
	return isServiceAccount
}

// PermissionsFromContext returns the caller's permission set, or nil, false on unauthenticated paths.
func PermissionsFromContext(ctx context.Context) (*authz.PermissionSet, bool) {
	ps, ok := ctx.Value(ContextKeyUserPermissions).(*authz.PermissionSet)
	return ps, ok
}

func GetRemoteAddrFromContext(ctx context.Context) string {
	remoteAddr, _ := ctx.Value(ContextKeyRemoteAddr).(string)
	return remoteAddr
}

func NewActivityBatchID() func(ctx huma.Context, next func(huma.Context)) {
	return func(ctx huma.Context, next func(huma.Context)) {
		if batchID := strings.TrimSpace(ctx.Header(HeaderActivityBatchID)); batchID != "" {
			ctx = huma.WithContext(ctx, activity.WithActivityBatchID(ctx.Context(), batchID))
		}
		next(ctx)
	}
}
