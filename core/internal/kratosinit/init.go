// Package kratosinit installs Kratos v3's own default weighted-round-robin
// selector before the transport/grpc package captures it in its balancer.
// The Go specification orders ready packages by import path; this module's
// path sorts before github.com/go-kratos/kratos/v3/transport/grpc.
package kratosinit

import (
	"github.com/go-kratos/kratos/v3/selector"
	"github.com/go-kratos/kratos/v3/selector/wrr"
)

func init() {
	if selector.GlobalSelector() == nil {
		selector.SetGlobalSelector(wrr.NewBuilder())
	}
}
