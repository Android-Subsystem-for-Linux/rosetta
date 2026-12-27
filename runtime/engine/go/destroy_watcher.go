package engine

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"math/rand/v2"
	"net"
	"net/http"
	"time"

	"github.com/containerd/log"
)

const containerDestroyEventsURL = "http://docker/events?filters=%7B%22type%22%3A%5B%22container%22%5D%2C%22event%22%3A%5B%22destroy%22%5D%7D"

type dockerDestroyEvent struct {
	Type   string `json:"Type"`
	Action string `json:"Action"`
	Actor  struct {
		ID string `json:"ID"`
	} `json:"Actor"`
}

// watchContainerDestroys subscribes to Docker Engine's local event stream over
// socketPath and notifies onDestroy with the ASL container ID ("moby:<id>")
// whenever a container is permanently removed (docker rm), rather than stopped.
func watchContainerDestroys(ctx context.Context, socketPath string, onDestroy func(containerID string)) {
	if socketPath == "" || onDestroy == nil {
		return
	}
	dialer := &net.Dialer{Timeout: 5 * time.Second}
	transport := &http.Transport{
		DialContext: func(dialCtx context.Context, _, _ string) (net.Conn, error) {
			return dialer.DialContext(dialCtx, "unix", socketPath)
		},
	}
	defer transport.CloseIdleConnections()
	client := &http.Client{Transport: transport}

	const (
		minBackoff = 200 * time.Millisecond
		maxBackoff = 5 * time.Second
	)
	backoff := minBackoff
	for ctx.Err() == nil {
		attemptStart := time.Now()
		err := streamDestroyEvents(ctx, client, onDestroy)
		if ctx.Err() != nil {
			return
		}
		if err == nil || time.Since(attemptStart) >= time.Second {
			backoff = minBackoff
		}
		if err != nil {
			log.G(ctx).WithError(err).WithField("backoff", backoff).Debug("engine: container destroy watcher reconnecting")
		}
		jitter := time.Duration(rand.Int64N(int64(backoff/4) + 1))
		timer := time.NewTimer(backoff + jitter)
		select {
		case <-ctx.Done():
			timer.Stop()
			return
		case <-timer.C:
		}
		if err != nil {
			backoff = min(backoff*2, maxBackoff)
		}
	}
}

func streamDestroyEvents(ctx context.Context, client *http.Client, onDestroy func(containerID string)) error {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, containerDestroyEventsURL, nil)
	if err != nil {
		return err
	}
	resp, err := client.Do(req)
	if err != nil {
		return err
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		return errors.New(resp.Status)
	}
	dec := json.NewDecoder(resp.Body)
	for {
		var ev dockerDestroyEvent
		if err := dec.Decode(&ev); err != nil {
			if errors.Is(err, io.EOF) {
				return nil
			}
			return err
		}
		if ev.Type == "container" && ev.Action == "destroy" && ev.Actor.ID != "" {
			onDestroy(containerID("moby", ev.Actor.ID))
		}
	}
}
