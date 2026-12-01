#pragma once

#include <cstdint>
#include <functional>
#include <iostream>
#include <memory>
#include <mutex>
#include <string>

#include "platform/cancel.hpp"
#include "rosetta/runsc/runsc.pb.h"
#include "runsc/prometheus.hpp"

namespace rose::runsc {

struct MetricServerConfig {
  std::string address = "127.0.0.1:8080";
  std::string prefix = "runsc_";
};

// Validates a Prometheus exporter prefix (`^(?:[a-zA-Z_:][a-zA-Z0-9_:]*)?$`).
bool IsValidExporterPrefix(const std::string& prefix);

// Serves `GET /metrics` over loopback HTTP, scraping running/paused containers in parallel.
class MetricServer {
 public:
  using QueryFn = std::function<bool(const std::shared_ptr<platform::CancelToken>& cancel,
                                     const rosetta::runsc::Start& start, std::string* stdout_data,
                                     std::string* error)>;

  MetricServer(MetricServerConfig config, std::string serial, QueryFn query_fn = {});

  // Runs the HTTP server until `cancel` triggers, printing `http://<addr>/metrics\n` once bound.
  bool Run(const std::shared_ptr<platform::CancelToken>& cancel, std::ostream* output,
           std::string* error);

 private:
  bool DefaultQuery(const std::shared_ptr<platform::CancelToken>& cancel,
                    const rosetta::runsc::Start& start, std::string* stdout_data,
                    std::string* error) const;
  bool Scrape(const std::shared_ptr<platform::CancelToken>& cancel, const std::string& filter,
              MetricFamilyMap* merged, std::string* error);

  MetricServerConfig config_;
  std::string serial_;
  QueryFn query_fn_;
  std::mutex scraping_mu_;
};

bool RunMetricServer(const std::shared_ptr<platform::CancelToken>& cancel,
                     const std::string& serial, const MetricServerConfig& config,
                     std::ostream* output, std::string* error);

}  // namespace rose::runsc
