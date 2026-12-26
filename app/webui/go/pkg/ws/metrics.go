package ws

import (
	"maps"
	"slices"
	"strconv"
	"sync"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	WebSocketMetrics struct {
		counters    map[string]*atomic.Int64
		connections map[string]types.WebSocketConnectionInfo
		seq         atomic.Uint64
		mu          sync.RWMutex
	}
)

func NewWebSocketMetrics() *WebSocketMetrics {
	return &WebSocketMetrics{
		counters: map[string]*atomic.Int64{
			types.WSKindProjectLogs:    {},
			types.WSKindContainerLogs:  {},
			types.WSKindContainerStats: {},
			types.WSKindContainerExec:  {},
			types.WSKindSystemStats:    {},
			types.WSKindServiceLogs:    {},
			types.WSKindDiagnostics:    {},
		},
		connections: make(map[string]types.WebSocketConnectionInfo),
	}
}

func (m *WebSocketMetrics) Snapshot() types.WebSocketMetricsSnapshot {
	return types.WebSocketMetricsSnapshot{
		ProjectLogsActive:   m.counters[types.WSKindProjectLogs].Load(),
		ContainerLogsActive: m.counters[types.WSKindContainerLogs].Load(),
		ContainerStats:      m.counters[types.WSKindContainerStats].Load(),
		ContainerExec:       m.counters[types.WSKindContainerExec].Load(),
		SystemStats:         m.counters[types.WSKindSystemStats].Load(),
		ServiceLogsActive:   m.counters[types.WSKindServiceLogs].Load(),
		DiagnosticsActive:   m.counters[types.WSKindDiagnostics].Load(),
	}
}

func (m *WebSocketMetrics) Connections() []types.WebSocketConnectionInfo {
	m.mu.RLock()
	defer m.mu.RUnlock()
	return slices.AppendSeq(make([]types.WebSocketConnectionInfo, 0, len(m.connections)), maps.Values(m.connections))
}

func (m *WebSocketMetrics) RegisterConnection(info types.WebSocketConnectionInfo) string {
	if info.ID == "" {
		info.ID = "ws-" + strconv.FormatUint(m.seq.Add(1), 10)
	}
	if info.StartedAt.IsZero() {
		info.StartedAt = time.Now().UTC()
	}
	m.mu.Lock()
	m.connections[info.ID] = info
	m.mu.Unlock()
	if counter, ok := m.counters[info.Kind]; ok {
		counter.Add(1)
	}
	return info.ID
}

func (m *WebSocketMetrics) UnregisterConnection(id string) {
	m.mu.Lock()
	info := m.connections[id]
	delete(m.connections, id)
	m.mu.Unlock()
	if counter, ok := m.counters[info.Kind]; ok {
		counter.Add(-1)
	}
}
