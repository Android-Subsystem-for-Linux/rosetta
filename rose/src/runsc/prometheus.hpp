#pragma once

#include <map>
#include <string>
#include <string_view>
#include <vector>

namespace rose::runsc {

inline constexpr const char* kPrometheusContentType = "text/plain; version=0.0.4; charset=utf-8";

struct MetricFamily {
  std::string name;
  std::string help;
  std::string type;
  std::vector<std::string> sample_lines;
};

using MetricFamilyMap = std::map<std::string, MetricFamily>;

// Parses Prometheus text exposition format 0.0.4 into named MetricFamilies.
bool ParsePrometheusText(std::string_view text, MetricFamilyMap* out, std::string* error);

// Merges `snapshot` into `target`, failing if a metric's TYPE or HELP differs across containers.
bool MergeMetricFamilies(MetricFamilyMap* target, const MetricFamilyMap& snapshot,
                         std::string* error);

// Serializes families in sorted metric name order in Prometheus text format 0.0.4.
std::string FormatPrometheusText(const MetricFamilyMap& families);

}  // namespace rose::runsc
