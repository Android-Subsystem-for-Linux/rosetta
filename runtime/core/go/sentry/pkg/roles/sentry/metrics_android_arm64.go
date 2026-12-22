//go:build android && arm64

package sentry

import (
	"bufio"
	"bytes"
	"context"
	"fmt"
	"regexp"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/hosted/bytestream"
	"google.golang.org/protobuf/encoding/prototext"
	"gvisor.dev/gvisor/pkg/metric"
	"gvisor.dev/gvisor/pkg/prometheus"
)

var metricPrefix = regexp.MustCompile(`^(?:[a-zA-Z_:][a-zA-Z0-9_:]*)?$`)

func (s *Sentry) MetricMetadata() (StreamDescriptors, error) {
	registration, err := metric.GetMetricRegistration()
	if err != nil {
		return StreamDescriptors{}, err
	}
	return s.startStream(func(ctx context.Context, out *bytestream.Writer) error {
		text, err := (prototext.MarshalOptions{Multiline: true, EmitASCII: true}).Marshal(registration)
		if err != nil {
			return err
		}
		return out.CopyFrom(ctx, bytes.NewReader(text))
	})
}

func (s *Sentry) ExportMetrics(prefix, filter string) (StreamDescriptors, error) {
	if !metricPrefix.MatchString(prefix) {
		return StreamDescriptors{}, fmt.Errorf("sentry: 无效的 Prometheus 指标前缀 %q", prefix)
	}
	var opts metric.SnapshotOptions
	if filter != "" {
		re, err := regexp.Compile(filter)
		if err != nil {
			return StreamDescriptors{}, fmt.Errorf("sentry: 指标过滤 %q: %w", filter, err)
		}
		opts.Filter = func(m *prometheus.Metric) bool { return re.MatchString(m.Name) }
	}
	return s.startStream(func(_ context.Context, out *bytestream.Writer) error {
		snapshot, err := metric.GetSnapshot(opts)
		if err != nil {
			return err
		}
		buffer := bufio.NewWriter(out)
		_, err = prometheus.Write(buffer, prometheus.ExportOptions{},
			map[*prometheus.Snapshot]prometheus.SnapshotExportOptions{
				snapshot: {ExporterPrefix: prefix, ExtraLabels: map[string]string{"sandbox": s.containerID}},
			})
		if err != nil {
			return err
		}
		return buffer.Flush()
	})
}
