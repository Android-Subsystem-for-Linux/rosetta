package runsc

import (
	"bytes"
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"maps"
	"net"
	"net/http"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	runscpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/runsc"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/cmd/internal/adb"
	dto "github.com/prometheus/client_model/go"
	"github.com/prometheus/common/expfmt"
	"github.com/prometheus/common/model"
	"golang.org/x/sync/errgroup"
)

type metricServer struct {
	address, prefix, serial string
	scraping                sync.Mutex
}

const metricScrapeTimeout = 30 * time.Second

var exporterPrefix = regexp.MustCompile(`^(?:[a-zA-Z_:][a-zA-Z0-9_:]*)?$`)

func (c *commandLine) parseMetricServer(args []string) error {
	flags := flag.NewFlagSet("runsc metric-server", flag.ContinueOnError)
	server := new(metricServer)
	flags.StringVar(&server.address, "listen", "127.0.0.1:8080", "Mac 回环监听`地址`，端口 0 由系统分配")
	flags.StringVar(&server.prefix, "exporter-prefix", "runsc_", "Prometheus 指标名前缀")
	args, err := c.parseFlags(flags, args,
		"runsc [全局选项] metric-server [--listen <Mac 回环地址:端口>] [--exporter-prefix <前缀>]")
	if err != nil {
		return err
	}
	if len(args) != 0 {
		return fmt.Errorf("runsc metric-server: 不接受位置参数，收到 %q", args)
	}
	host, port, err := net.SplitHostPort(server.address)
	if err != nil || !net.ParseIP(host).IsLoopback() {
		return fmt.Errorf("runsc metric-server: --listen 须为 Mac 回环 IP 和端口，收到 %q", server.address)
	}
	if _, err := strconv.ParseUint(port, 10, 16); err != nil {
		return fmt.Errorf("runsc metric-server: 无效的监听端口 %q", port)
	}
	if !exporterPrefix.MatchString(server.prefix) {
		return fmt.Errorf("runsc metric-server: 无效的指标前缀 %q", server.prefix)
	}
	c.metricServer = server
	return nil
}

func (m *metricServer) run(ctx context.Context, serial string, output io.Writer) error {
	device := adbBridge{Device: adb.Device{Serial: serial}}
	if err := device.Resolve(ctx); err != nil {
		return err
	}
	m.serial = device.Serial
	listener, err := net.Listen("tcp", m.address)
	if err != nil {
		return err
	}
	defer func() { _ = listener.Close() }()
	if _, err := fmt.Fprintf(output, "http://%s/metrics\n", listener.Addr()); err != nil {
		return err
	}
	mux := http.NewServeMux()
	mux.HandleFunc("GET /metrics", m.serveMetrics)
	server := &http.Server{
		Handler: mux, ReadHeaderTimeout: 5 * time.Second, WriteTimeout: metricScrapeTimeout + 5*time.Second,
		BaseContext: func(net.Listener) context.Context { return ctx },
	}
	done := make(chan error, 1)
	go func() { done <- server.Serve(listener) }()
	select {
	case err := <-done:
		return err
	case <-ctx.Done():
		shutdown, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		return server.Shutdown(shutdown)
	}
}

func (m *metricServer) serveMetrics(w http.ResponseWriter, r *http.Request) {
	filter := r.URL.Query().Get("runsc-sandbox-metrics-filter")
	if _, err := regexp.Compile(filter); err != nil {
		http.Error(w, "invalid runsc-sandbox-metrics-filter", http.StatusBadRequest)
		return
	}
	if !m.scraping.TryLock() {
		http.Error(w, "scrape already running", http.StatusServiceUnavailable)
		return
	}
	defer m.scraping.Unlock()
	ctx, cancel := context.WithTimeout(r.Context(), metricScrapeTimeout)
	defer cancel()
	families, err := m.scrape(ctx, filter)
	if err != nil {
		http.Error(w, err.Error(), http.StatusServiceUnavailable)
		return
	}
	format := expfmt.NewFormat(expfmt.TypeTextPlain)
	w.Header().Set("Content-Type", string(format))
	encoder := expfmt.NewEncoder(w, format)
	for _, name := range slices.Sorted(maps.Keys(families)) {
		if err := encoder.Encode(families[name]); err != nil {
			return
		}
	}
}

func (m *metricServer) scrape(ctx context.Context, filter string) (map[string]*dto.MetricFamily, error) {
	data, err := m.request(ctx, &runscpb.Start{Command: &runscpb.Start_ListContainers{
		ListContainers: &runscpb.ListContainers{Format: runscpb.ListContainers_JSON},
	}})
	if err != nil {
		return nil, err
	}
	var containers []struct {
		ID     string `json:"id"`
		Status string `json:"status"`
	}
	if err := json.Unmarshal(data, &containers); err != nil {
		return nil, fmt.Errorf("runsc list: %w", err)
	}
	snapshots := make([]map[string]*dto.MetricFamily, len(containers))
	group, ctx := errgroup.WithContext(ctx)
	group.SetLimit(4)
	for i, container := range containers {
		if container.Status != "running" && container.Status != "paused" {
			continue
		}
		group.Go(func() error {
			if err := ctx.Err(); err != nil {
				return err
			}
			data, err := m.request(ctx, metricExportRequest(container.ID, m.prefix, filter))
			if err != nil {
				return fmt.Errorf("容器 %q: %w", container.ID, err)
			}
			parser := expfmt.NewTextParser(model.LegacyValidation)
			snapshots[i], err = parser.TextToMetricFamilies(bytes.NewReader(data))
			if err != nil {
				return fmt.Errorf("容器 %q 的指标: %w", container.ID, err)
			}
			return nil
		})
	}
	if err := group.Wait(); err != nil {
		return nil, err
	}
	families := make(map[string]*dto.MetricFamily)
	for _, snapshot := range snapshots {
		for name, series := range snapshot {
			if current := families[name]; current != nil {
				if current.GetType() != series.GetType() || current.GetHelp() != series.GetHelp() {
					return nil, fmt.Errorf("指标 %q 在不同容器中的定义不一致", name)
				}
				current.Metric = append(current.Metric, series.Metric...)
			} else {
				families[name] = series
			}
		}
	}
	return families, nil
}

func (m *metricServer) request(ctx context.Context, start *runscpb.Start) ([]byte, error) {
	var stdout, stderr bytes.Buffer
	session := &edge{start: start, stdin: http.NoBody, stdout: &stdout, stderr: &stderr}
	if code := session.run(ctx, m.serial); code != 0 {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		return nil, fmt.Errorf("设备查询失败 (exit %d): %s", code, strings.TrimSpace(stderr.String()))
	}
	return stdout.Bytes(), nil
}
