package stats

import (
	"cmp"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"strings"
	"sync"
	"time"

	"golang.org/x/sync/errgroup"
	"golang.org/x/sync/singleflight"

	mobyContainer "github.com/moby/moby/api/types/container"
	mobyClient "github.com/moby/moby/client"

	kit "kit.getarcane.app"
	"kit.getarcane.app/cache"
	"kit.getarcane.app/docker/streams/stats"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/pagination"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/timeouts"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	Service struct {
		flight        singleflight.Group
		getClient     func(context.Context) (*mobyClient.Client, error)
		dockerHost    func() (string, error)
		cache         *cache.Cache[string, cachedStats]
		inspectCache  *cache.Cache[string, mobyContainer.InspectResponse]
		history       stats.Store
		sampleTimeout time.Duration
		batchTimeout  time.Duration
	}

	cachedStats struct {
		network   *networkRate
		fetchedAt time.Time
		stats     mobyContainer.StatsResponse
		// baseline reports that stats carries a previous CPU sample, without which CPU usage cannot be computed.
		baseline bool
	}

	networkRate struct {
		rx, tx float64
	}

	ioBytes struct {
		rx, tx, read, write uint64
	}

	resourceSample struct {
		inspect *mobyContainer.InspectResponse
		stats   mobyContainer.StatsResponse
	}

	Params struct {
		GetClient     func(context.Context) (*mobyClient.Client, error)
		DockerHost    func() (string, error)
		CacheTTL      time.Duration
		SampleTimeout time.Duration
		BatchTimeout  time.Duration
	}
)

const (
	ContainerResourceSampleTTL          = 5 * time.Second
	ContainerResourceBaselineTTL        = time.Minute
	ContainerResourceSampleCacheSize    = 4096
	ContainerResourceCollectConcurrency = 16
	ContainerResourceCollectTimeout     = 3 * time.Second
	ContainerMetricsCollectTimeout      = 20 * time.Second
)

func New(p Params) *Service {
	return &Service{
		getClient:  p.GetClient,
		dockerHost: p.DockerHost,
		cache: &cache.Cache[string, cachedStats]{
			Capacity:        ContainerResourceSampleCacheSize,
			TTL:             p.CacheTTL,
			JanitorInterval: p.CacheTTL,
		},
		// Restart count and start time only change on restart, so metrics reuse inspects for a minute.
		inspectCache: &cache.Cache[string, mobyContainer.InspectResponse]{
			Capacity:        ContainerResourceSampleCacheSize,
			TTL:             time.Minute,
			JanitorInterval: time.Minute,
		},
		sampleTimeout: kit.Ternary(p.SampleTimeout > 0, p.SampleTimeout, ContainerResourceCollectTimeout),
		batchTimeout:  kit.Ternary(p.BatchTimeout > 0, p.BatchTimeout, timeouts.DefaultDockerAPI),
	}
}

func (s *Service) Stream(ctx context.Context, containerID string, statsChan chan<- any) error {
	dockerHost, err := s.dockerHost()
	if err != nil {
		return err
	}
	dockerClient, err := s.getClient(ctx)
	if err != nil {
		return fmt.Errorf("failed to connect to Docker: %w", err)
	}

	statsResponse, err := dockerClient.ContainerStats(ctx, containerID, mobyClient.ContainerStatsOptions{Stream: true})
	if err != nil {
		return fmt.Errorf("failed to start stats stream: %w", err)
	}
	defer func() { _ = statsResponse.Body.Close() }()

	decoder := jsontext.NewDecoder(statsResponse.Body)
	historySent := false

	for {
		if cancellationErr := ctx.Err(); cancellationErr != nil {
			return cancellationErr
		}

		var statsData mobyContainer.StatsResponse
		if unmarshalDecodeErr := json.UnmarshalDecode(decoder, &statsData); unmarshalDecodeErr != nil {
			if ctx.Err() != nil {
				return ctx.Err()
			}
			if errors.Is(unmarshalDecodeErr, io.EOF) {
				return nil
			}
			return fmt.Errorf("failed to decode stats: %w", unmarshalDecodeErr)
		}

		currentSample := stats.BuildSample(statsData)
		payload := stats.StatsStreamPayload{
			StatsResponse:        statsData,
			CurrentHistorySample: currentSample,
			StatsHistory: s.history.Record(stats.RecordRequest{
				RecordedAt:     kit.Ternary(statsData.Read.IsZero(), time.Now(), statsData.Read),
				ContainerID:    containerID,
				Sample:         currentSample,
				IncludeHistory: !historySent,
			}),
		}
		if historySent && statsData.PreCPUStats.SystemUsage != 0 {
			key := dockerHost + "\x00" + containerID
			previous, _, _ := s.cache.Get(key)
			s.cache.Set(cache.Entry[string, cachedStats]{
				Key:   key,
				Value: cachedStats{stats: statsData, fetchedAt: time.Now(), baseline: true, network: networkRateSince(previous.stats, statsData)},
			})
		}
		historySent = true

		select {
		case statsChan <- payload:
		case <-ctx.Done():
			return ctx.Err()
		}
	}
}

func (s *Service) Collect(ctx context.Context, items []types.ContainerSummary, maxAge time.Duration, waitForBaseline bool) (map[string]*types.ContainerResourceSample, error) {
	ids := make([]string, 0, len(items))
	for i := range items {
		if items[i].State == string(mobyContainer.StateRunning) {
			ids = append(ids, items[i].ID)
		}
	}
	raw, err := collect(ctx, s.batchTimeout, ids, func(ctx context.Context, id string) (cachedStats, error) {
		return s.fetch(ctx, id, maxAge, waitForBaseline)
	})
	samples := make(map[string]*types.ContainerResourceSample, len(raw))
	for id, sample := range raw {
		statsData := sample.stats
		built := stats.BuildSample(statsData)
		totals := ioTotals(statsData)
		var cpuPercent, rxRate, txRate *float64
		if sample.baseline {
			cpuPercent = new(float64(built.CPUTenths) / 10)
		}
		if sample.network != nil {
			rxRate, txRate = new(sample.network.rx), new(sample.network.tx)
		}
		samples[id] = &types.ContainerResourceSample{ //exhaustruct:enforce
			CPUPercent:              cpuPercent,
			MemoryUsageBytes:        built.MemoryUsageBytes,
			MemoryLimitBytes:        statsData.MemoryStats.Limit,
			SampleTime:              statsData.Read,
			BlockReadBytes:          totals.read,
			BlockWriteBytes:         totals.write,
			NetworkRxBytes:          totals.rx,
			NetworkTxBytes:          totals.tx,
			NetworkRxBytesPerSecond: rxRate,
			NetworkTxBytesPerSecond: txRate,
			PIDs:                    statsData.PidsStats.Current,
		}
	}
	if err != nil {
		return samples, fmt.Errorf("failed to collect container resource samples: %w", err)
	}
	return samples, nil
}

func collect[T any](ctx context.Context, timeout time.Duration, ids []string, fetch func(context.Context, string) (T, error)) (map[string]T, error) {
	batchCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()

	g, groupCtx := errgroup.WithContext(batchCtx)
	g.SetLimit(ContainerResourceCollectConcurrency)
	results := make(map[string]T, len(ids))
	var mu sync.Mutex
	for _, id := range ids {
		g.Go(func() error {
			result, err := fetch(groupCtx, id)
			if err != nil {
				if groupCtx.Err() != nil {
					return groupCtx.Err()
				}
				slog.WarnContext(groupCtx, "Failed to collect container resource sample", "containerId", id, "error", err)
				return nil
			}
			mu.Lock()
			results[id] = result
			mu.Unlock()
			return nil
		})
	}
	return results, g.Wait()
}

func (s *Service) fetch(ctx context.Context, containerID string, maxAge time.Duration, waitForBaseline bool) (cachedStats, error) {
	dockerHost, hostErr := s.dockerHost()
	if hostErr != nil {
		return cachedStats{}, hostErr
	}
	key := dockerHost + "\x00" + containerID
	if cached, ok, _ := s.cache.Get(key); ok && time.Since(cached.fetchedAt) < maxAge && (cached.baseline || !waitForBaseline) {
		return cached, nil
	}

	// Callers that need a baseline never share a flight that may skip it.
	ch := s.flight.DoChan(fmt.Sprintf("%s\x00%t", key, waitForBaseline), func() (any, error) {
		flightCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), s.sampleTimeout)
		defer cancel()

		dockerClient, err := s.getClient(flightCtx)
		if err != nil {
			return nil, fmt.Errorf("failed to connect to Docker: %w", err)
		}
		previous, hasPrevious, _ := s.cache.Get(key)
		includePrevious := waitForBaseline && !hasPrevious
		networkBaseline := previous.stats
		if includePrevious {
			// Docker's previous sample only carries CPU, so a quick first reading gives the network rate a baseline.
			if first, firstErr := readStats(flightCtx, dockerClient, containerID, false); firstErr == nil {
				networkBaseline = first
			}
		}
		statsData, err := readStats(flightCtx, dockerClient, containerID, includePrevious)
		if err != nil {
			return nil, err
		}
		if hasPrevious {
			statsData.PreCPUStats = previous.stats.CPUStats
			statsData.PreRead = previous.stats.Read
		}
		sample := cachedStats{
			stats:     statsData,
			fetchedAt: time.Now(),
			baseline:  hasPrevious || includePrevious,
			network:   networkRateSince(networkBaseline, statsData),
		}
		s.cache.Set(cache.Entry[string, cachedStats]{
			Key:   key,
			Value: sample,
		})
		return sample, nil
	})

	fetchCtx, cancel := context.WithTimeout(ctx, s.sampleTimeout)
	defer cancel()
	select {
	case <-fetchCtx.Done():
		return cachedStats{}, fetchCtx.Err()
	case res := <-ch:
		if res.Err != nil {
			return cachedStats{}, res.Err
		}
		sample, ok := res.Val.(cachedStats)
		if !ok {
			return cachedStats{}, errors.New("resource sample flight returned unexpected type")
		}
		return sample, nil
	}
}

func readStats(ctx context.Context, dockerClient *mobyClient.Client, containerID string, includePrevious bool) (mobyContainer.StatsResponse, error) {
	statsResponse, err := dockerClient.ContainerStats(ctx, containerID, mobyClient.ContainerStatsOptions{
		Stream:                false,
		IncludePreviousSample: includePrevious,
	})
	if err != nil {
		return mobyContainer.StatsResponse{}, fmt.Errorf("failed to fetch container stats: %w", err)
	}
	defer func() { _ = statsResponse.Body.Close() }()

	var statsData mobyContainer.StatsResponse
	if decodeErr := json.UnmarshalDecode(jsontext.NewDecoder(statsResponse.Body), &statsData); decodeErr != nil {
		return mobyContainer.StatsResponse{}, fmt.Errorf("failed to decode container stats: %w", decodeErr)
	}
	if statsData.Read.IsZero() {
		statsData.Read = time.Now() // keep: StatsResponse is filled by json.UnmarshalDecode and has ~15 nested fields
	}
	return statsData, nil
}

// networkRateSince reports bytes per second between two samples, or nil without a usable previous sample or after a counter reset.
func networkRateSince(previous, current mobyContainer.StatsResponse) *networkRate {
	seconds := current.Read.Sub(previous.Read).Seconds()
	before, after := ioTotals(previous), ioTotals(current)
	if previous.Read.IsZero() || seconds <= 0 || after.rx < before.rx || after.tx < before.tx {
		return nil
	}
	return &networkRate{rx: float64(after.rx-before.rx) / seconds, tx: float64(after.tx-before.tx) / seconds}
}

func ioTotals(statsData mobyContainer.StatsResponse) ioBytes {
	var totals ioBytes
	for _, network := range statsData.Networks {
		totals.rx += network.RxBytes
		totals.tx += network.TxBytes
	}
	for _, entry := range statsData.BlkioStats.IoServiceBytesRecursive {
		switch strings.ToLower(entry.Op) {
		case "read":
			totals.read += entry.Value
		case "write":
			totals.write += entry.Value
		}
	}
	return totals
}

func ContainerResourceSampleSort(sort string, descending bool) pagination.SortOption[types.ContainerSummary] {
	value := func(sample *types.ContainerResourceSample) float64 { return float64(sample.MemoryUsageBytes) }
	switch sort {
	case types.ContainerSortCPUUsage:
		value = func(sample *types.ContainerResourceSample) float64 { return kit.FromPtr(sample.CPUPercent) }
	case types.ContainerSortNetworkRate:
		value = func(sample *types.ContainerResourceSample) float64 {
			return kit.FromPtr(sample.NetworkRxBytesPerSecond) + kit.FromPtr(sample.NetworkTxBytesPerSecond)
		}
	}

	tieBreak := func(a, b types.ContainerSummary) int {
		if c := CompareContainerNamesForSort(a, b); c != 0 {
			return c
		}
		return strings.Compare(a.ID, b.ID)
	}

	return func(a, b types.ContainerSummary) int {
		if a.ResourceSample == nil && b.ResourceSample == nil {
			return tieBreak(a, b)
		}
		if a.ResourceSample == nil {
			return 1
		}
		if b.ResourceSample == nil {
			return -1
		}

		valueA, valueB := value(a.ResourceSample), value(b.ResourceSample)
		if valueA == valueB {
			return tieBreak(a, b)
		}
		return kit.Ternary((valueA < valueB) != descending, -1, 1)
	}
}

func CompareContainerNamesForSort(a, b types.ContainerSummary) int {
	firstName := func(names []string) string {
		if len(names) == 0 {
			return ""
		}
		return names[0]
	}
	nameA, nameB := firstName(a.Names), firstName(b.Names)
	return cmp.Or(
		strings.Compare(strings.ToLower(nameA), strings.ToLower(nameB)),
		strings.Compare(nameA, nameB),
	)
}

func ContainerResourceSortPermissionDenied(ps *authz.PermissionSet, envID, sort string) bool {
	if !types.IsContainerResourceSort(sort) {
		return false
	}
	return !ps.Allows(authz.PermContainersRead, envID)
}
