// Package discovery 将共享集群库投影为 Kratos 服务发现。
package discovery

import (
	"context"
	"errors"
	"sync"
	"time"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/cluster"
	kr "github.com/go-kratos/kratos/v3/registry"
)

const (
	SvcRegistry  = "rosetta.registry"
	SvcWorker    = "rosetta.worker"
	pollInterval = 200 * time.Millisecond
)

type Discovery struct{ store *cluster.Store }

func New(store *cluster.Store) *Discovery { return &Discovery{store: store} }

var _ kr.Discovery = (*Discovery)(nil)

func (d *Discovery) GetService(ctx context.Context, serviceName string) ([]*kr.ServiceInstance, error) {
	if serviceName != SvcRegistry && serviceName != SvcWorker {
		return nil, nil
	}
	term, err := d.store.Term(ctx)
	if err != nil {
		return nil, err
	}
	members, err := d.store.Members(ctx)
	if err != nil {
		return nil, err
	}
	out := make([]*kr.ServiceInstance, 0, len(members))
	for _, member := range members {
		if member.JoinedTerm != term {
			continue
		}
		endpoint := member.RegistryEndpoint
		if serviceName == SvcWorker {
			if member.Kind != registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER {
				continue
			}
			endpoint = member.WorkerEndpoint
		}
		if endpoint == "" {
			continue
		}
		kind := "gateway"
		if member.Kind == registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER {
			kind = "sentry-worker"
		}
		out = append(out, &kr.ServiceInstance{
			ID: member.ID, Name: serviceName, Version: "v1",
			Endpoints: []string{endpoint},
			Metadata:  map[string]string{"kind": kind, "container_id": member.ContainerID},
		})
	}
	return out, nil
}

func (d *Discovery) Watch(ctx context.Context, serviceName string) (kr.Watcher, error) {
	if serviceName != SvcRegistry && serviceName != SvcWorker {
		return nil, errors.New("discovery: 未知服务名")
	}
	revision, err := d.store.Revision(ctx)
	if err != nil {
		return nil, err
	}
	watchCtx, cancel := context.WithCancel(ctx)
	return &watcher{
		discovery: d, name: serviceName, ctx: watchCtx, cancel: cancel,
		ticker: time.NewTicker(pollInterval), revision: revision, first: true,
	}, nil
}

type watcher struct {
	discovery *Discovery
	name      string
	ctx       context.Context
	cancel    context.CancelFunc
	ticker    *time.Ticker
	revision  uint64
	first     bool
	once      sync.Once
}

func (w *watcher) Next() ([]*kr.ServiceInstance, error) {
	if w.first {
		w.first = false
		return w.discovery.GetService(w.ctx, w.name)
	}
	for {
		select {
		case <-w.ctx.Done():
			return nil, w.ctx.Err()
		case <-w.ticker.C:
			revision, err := w.discovery.store.Revision(w.ctx)
			if err != nil {
				return nil, err
			}
			if revision != w.revision {
				w.revision = revision
				return w.discovery.GetService(w.ctx, w.name)
			}
		}
	}
}

func (w *watcher) Stop() error {
	w.once.Do(func() {
		w.cancel()
		w.ticker.Stop()
	})
	return nil
}
