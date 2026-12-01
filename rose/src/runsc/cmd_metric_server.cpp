#include "runsc/cmd_metric_server.hpp"

#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Warray-bounds"
#include <httplib.h>
#pragma GCC diagnostic pop
#include <re2/re2.h>

#include <atomic>
#include <chrono>
#include <cstdlib>
#include <mutex>
#include <nlohmann/json.hpp>
#include <string>
#include <thread>
#include <vector>

#include "adb/adb.hpp"
#include "platform/net.hpp"
#include "runsc/edge_session.hpp"

namespace rose::runsc {

namespace {

constexpr int kMaxScrapeWorkers = 4;
constexpr auto kMetricScrapeTimeout = std::chrono::seconds(30);

std::string Trim(std::string_view s) {
  while (!s.empty() &&
         (s.front() == ' ' || s.front() == '\t' || s.front() == '\r' || s.front() == '\n')) {
    s.remove_prefix(1);
  }
  while (!s.empty() &&
         (s.back() == ' ' || s.back() == '\t' || s.back() == '\r' || s.back() == '\n')) {
    s.remove_suffix(1);
  }
  return std::string(s);
}

}  // namespace

bool IsValidExporterPrefix(const std::string& prefix) {
  static const re2::RE2 kPattern(R"(^(?:[a-zA-Z_:][a-zA-Z0-9_:]*)?$)");
  return re2::RE2::FullMatch(prefix, kPattern);
}

MetricServer::MetricServer(MetricServerConfig config, std::string serial, QueryFn query_fn)
    : config_(std::move(config)), serial_(std::move(serial)), query_fn_(std::move(query_fn)) {
  if (!query_fn_) {
    query_fn_ = [this](const std::shared_ptr<platform::CancelToken>& c,
                       const rosetta::runsc::Start& s, std::string* out,
                       std::string* err) { return DefaultQuery(c, s, out, err); };
  }
}

bool MetricServer::DefaultQuery(const std::shared_ptr<platform::CancelToken>& cancel,
                                const rosetta::runsc::Start& start, std::string* stdout_data,
                                std::string* error) const {
  std::string out_buf;
  std::string err_buf;
  EdgeSession session;
  session.set_start(start);
  session.set_stdin_reader([](void*, size_t, std::string*) -> ssize_t { return 0; });
  session.set_stdout_writer([&out_buf](const void* buf, size_t len, std::string*) {
    out_buf.append(static_cast<const char*>(buf), len);
    return true;
  });
  session.set_stderr_writer([&err_buf](const void* buf, size_t len, std::string*) {
    err_buf.append(static_cast<const char*>(buf), len);
    return true;
  });
  int code = session.Run(cancel, serial_);
  if (code != 0) {
    if (cancel && cancel->IsCancelled()) {
      if (error != nullptr) {
        *error = "context canceled";
      }
      return false;
    }
    if (error != nullptr) {
      *error = "设备查询失败 (exit " + std::to_string(code) + "): " + Trim(err_buf);
    }
    return false;
  }
  *stdout_data = std::move(out_buf);
  return true;
}

bool MetricServer::Scrape(const std::shared_ptr<platform::CancelToken>& cancel,
                          const std::string& filter, MetricFamilyMap* merged, std::string* error) {
  rosetta::runsc::Start list_req;
  list_req.mutable_list_containers()->set_format(rosetta::runsc::ListContainers::JSON);

  std::string list_json;
  if (!query_fn_(cancel, list_req, &list_json, error)) {
    return false;
  }

  nlohmann::json parsed;
  try {
    parsed = nlohmann::json::parse(list_json);
  } catch (const nlohmann::json::exception& e) {
    if (error != nullptr) {
      *error = std::string("runsc list: ") + e.what();
    }
    return false;
  }
  if (!parsed.is_array()) {
    if (error != nullptr) {
      *error = "runsc list: expected JSON array";
    }
    return false;
  }

  std::vector<std::string> targets;
  for (const auto& entry : parsed) {
    if (!entry.is_object()) {
      continue;
    }
    std::string status = entry.value("status", "");
    std::string id = entry.value("id", "");
    if ((status == "running" || status == "paused") && !id.empty()) {
      targets.push_back(std::move(id));
    }
  }

  std::vector<MetricFamilyMap> snapshots(targets.size());
  auto scrape_cancel = cancel ? cancel->CreateChild() : platform::CancelToken::Create();
  std::atomic<size_t> next_idx{0};
  std::mutex err_mu;
  std::string first_err;
  std::atomic<bool> failed{false};

  int worker_count =
      static_cast<int>(std::min<size_t>(static_cast<size_t>(kMaxScrapeWorkers), targets.size()));
  std::vector<std::thread> workers;
  workers.reserve(static_cast<size_t>(worker_count));

  for (int w = 0; w < worker_count; ++w) {
    workers.emplace_back([&]() {
      while (!failed.load(std::memory_order_acquire) && !scrape_cancel->IsCancelled()) {
        size_t idx = next_idx.fetch_add(1, std::memory_order_relaxed);
        if (idx >= targets.size()) {
          return;
        }
        const std::string& cid = targets[idx];
        rosetta::runsc::Start req;
        auto* exp = req.mutable_export_metrics();
        exp->set_container_id(cid);
        exp->set_prefix(config_.prefix);
        exp->set_filter(filter);

        std::string raw;
        std::string qerr;
        if (!query_fn_(scrape_cancel, req, &raw, &qerr)) {
          std::lock_guard<std::mutex> lk(err_mu);
          if (!failed.exchange(true, std::memory_order_acq_rel)) {
            first_err = "容器 \"" + cid + "\": " + qerr;
            scrape_cancel->Cancel();
          }
          return;
        }
        std::string perr;
        if (!ParsePrometheusText(raw, &snapshots[idx], &perr)) {
          std::lock_guard<std::mutex> lk(err_mu);
          if (!failed.exchange(true, std::memory_order_acq_rel)) {
            first_err = "容器 \"" + cid + "\" 的指标: " + perr;
            scrape_cancel->Cancel();
          }
          return;
        }
      }
    });
  }
  for (auto& t : workers) {
    t.join();
  }
  if (failed.load(std::memory_order_acquire)) {
    if (error != nullptr) {
      *error = first_err;
    }
    return false;
  }

  merged->clear();
  for (const auto& snap : snapshots) {
    if (!MergeMetricFamilies(merged, snap, error)) {
      return false;
    }
  }
  return true;
}

bool MetricServer::Run(const std::shared_ptr<platform::CancelToken>& cancel, std::ostream* output,
                       std::string* error) {
  std::string host;
  std::string port_str;
  if (!platform::SplitHostPort(config_.address, &host, &port_str, error)) {
    return false;
  }
  int requested_port = std::atoi(port_str.c_str());

  httplib::Server server;
  server.set_read_timeout(5, 0);
  server.set_write_timeout(35, 0);
  server.set_keep_alive_max_count(1);

  server.Get("/metrics", [this, cancel](const httplib::Request& req, httplib::Response& res) {
    std::string filter;
    if (req.has_param("runsc-sandbox-metrics-filter")) {
      filter = req.get_param_value("runsc-sandbox-metrics-filter");
    }
    if (!filter.empty()) {
      re2::RE2::Options opts;
      opts.set_log_errors(false);
      re2::RE2 compiled(filter, opts);
      if (!compiled.ok()) {
        res.status = 400;
        res.set_content("invalid runsc-sandbox-metrics-filter\n", "text/plain; charset=utf-8");
        return;
      }
    }

    std::unique_lock<std::mutex> scrape_lock(scraping_mu_, std::try_to_lock);
    if (!scrape_lock.owns_lock()) {
      res.status = 503;
      res.set_content("scrape already running\n", "text/plain; charset=utf-8");
      return;
    }

    auto scrape_cancel = cancel ? cancel->CreateChild() : platform::CancelToken::Create();
    std::atomic<bool> scrape_done{false};
    std::thread timer([scrape_cancel, &scrape_done]() {
      if (!scrape_cancel->WaitFor(kMetricScrapeTimeout) &&
          !scrape_done.load(std::memory_order_acquire)) {
        scrape_cancel->Cancel();
      }
    });

    MetricFamilyMap families;
    std::string scrape_err;
    bool ok = Scrape(scrape_cancel, filter, &families, &scrape_err);
    scrape_done.store(true, std::memory_order_release);
    scrape_cancel->Cancel();
    timer.join();

    if (!ok) {
      res.status = 503;
      res.set_content(scrape_err + "\n", "text/plain; charset=utf-8");
      return;
    }
    res.status = 200;
    res.set_content(FormatPrometheusText(families), kPrometheusContentType);
  });

  int bound_port = requested_port;
  if (requested_port == 0) {
    bound_port = server.bind_to_any_port(host);
    if (bound_port < 0) {
      if (error != nullptr) {
        *error = "listen " + config_.address + " failed";
      }
      return false;
    }
  } else {
    if (!server.bind_to_port(host, requested_port)) {
      if (error != nullptr) {
        *error = "listen " + config_.address + " failed";
      }
      return false;
    }
  }

  *output << "http://" << platform::JoinHostPort(host, static_cast<uint16_t>(bound_port))
          << "/metrics\n";
  output->flush();
  if (!output->good()) {
    server.stop();
    if (error != nullptr) {
      *error = "failed to write metric-server URL";
    }
    return false;
  }

  platform::CancelToken::Registration stop_reg;
  if (cancel) {
    stop_reg = cancel->OnCancel([&server]() { server.stop(); });
    if (cancel->IsCancelled()) {
      server.stop();
    }
  }

  bool ok = server.listen_after_bind();
  stop_reg.Reset();
  if (!ok && !(cancel && cancel->IsCancelled())) {
    if (error != nullptr) {
      *error = "metric-server listen_after_bind failed";
    }
    return false;
  }
  return true;
}

bool RunMetricServer(const std::shared_ptr<platform::CancelToken>& cancel,
                     const std::string& serial, const MetricServerConfig& config,
                     std::ostream* output, std::string* error) {
  adb::Device device(serial);
  if (!device.Resolve(cancel, error)) {
    return false;
  }
  MetricServer server(config, device.serial());
  return server.Run(cancel, output, error);
}

}  // namespace rose::runsc
