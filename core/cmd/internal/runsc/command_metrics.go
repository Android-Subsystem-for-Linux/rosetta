package runsc

import (
	"flag"

	runscpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/runsc"
)

func (c *commandLine) parseMetricExport(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc export-metrics", flag.ContinueOnError)
	prefix := flags.String("exporter-prefix", "runsc_", "Prometheus 指标名前缀")
	filter := flags.String("sandbox-metrics-filter", "", "按加前缀前的指标名匹配`正则表达式`")
	args, err := c.parseFlags(flags, args,
		"runsc export-metrics [--exporter-prefix <前缀>] [--sandbox-metrics-filter <正则表达式>] <容器 ID>")
	if err != nil {
		return nil, err
	}
	id, err := c.containerID("export-metrics", args)
	if err != nil {
		return nil, err
	}
	return metricExportRequest(id, *prefix, *filter), nil
}

func metricExportRequest(id, prefix, filter string) *runscpb.Start {
	return &runscpb.Start{Command: &runscpb.Start_ExportMetrics{ExportMetrics: &runscpb.ExportMetrics{
		ContainerId: id, Prefix: prefix, Filter: filter,
	}}}
}
