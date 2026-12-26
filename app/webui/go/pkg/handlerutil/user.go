package handlerutil

import (
	"context"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

func CurrentUserFromContext(ctx context.Context) (*types.Actor, bool) {
	value := ctx.Value(types.CurrentUserContextKey{})
	if actor, ok := value.(*types.Actor); ok {
		return actor, true
	}
	provider, ok := value.(types.ActorProvider)
	if !ok {
		return nil, false
	}
	return provider.Actor(), true
}
