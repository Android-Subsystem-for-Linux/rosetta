#include "runsc/prometheus.hpp"

#include <sstream>
#include <string>
#include <string_view>

namespace rose::runsc {

namespace {

std::string_view TrimSpaces(std::string_view s) {
  while (!s.empty() && (s.front() == ' ' || s.front() == '\t')) {
    s.remove_prefix(1);
  }
  while (!s.empty() && (s.back() == ' ' || s.back() == '\t' || s.back() == '\r')) {
    s.remove_suffix(1);
  }
  return s;
}

// Extracts the metric family name from a Prometheus sample line.
// For histogram/summary sub-series (_bucket, _count, _sum), maps back to the declared family
// when such a family already exists in `families`.
std::string ExtractSampleFamily(std::string_view line, const MetricFamilyMap& families) {
  size_t end = 0;
  while (end < line.size() && line[end] != '{' && line[end] != ' ' && line[end] != '\t') {
    ++end;
  }
  std::string raw(line.substr(0, end));
  if (families.count(raw) > 0) {
    return raw;
  }
  static constexpr std::string_view kSuffixes[] = {"_bucket", "_count", "_sum"};
  for (auto suffix : kSuffixes) {
    if (raw.size() > suffix.size() &&
        raw.compare(raw.size() - suffix.size(), suffix.size(), suffix) == 0) {
      std::string base = raw.substr(0, raw.size() - suffix.size());
      auto it = families.find(base);
      if (it != families.end() &&
          (it->second.type == "histogram" || it->second.type == "summary")) {
        return base;
      }
    }
  }
  return raw;
}

bool ValidateSampleLine(std::string_view line) {
  size_t i = 0;
  if (line.empty()) {
    return false;
  }
  // Metric name: [a-zA-Z_:][a-zA-Z0-9_:]*
  auto is_first = [](char c) {
    return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || c == '_' || c == ':';
  };
  auto is_rest = [&](char c) { return is_first(c) || (c >= '0' && c <= '9'); };
  if (!is_first(line[0])) {
    return false;
  }
  while (i < line.size() && is_rest(line[i])) {
    ++i;
  }
  if (i < line.size() && line[i] == '{') {
    ++i;
    bool in_quotes = false;
    bool escaped = false;
    while (i < line.size()) {
      char c = line[i++];
      if (in_quotes) {
        if (escaped) {
          escaped = false;
        } else if (c == '\\') {
          escaped = true;
        } else if (c == '"') {
          in_quotes = false;
        }
      } else {
        if (c == '"') {
          in_quotes = true;
        } else if (c == '}') {
          break;
        }
      }
    }
    if (in_quotes || (i == line.size() && line.back() != '}')) {
      return false;
    }
  }
  if (i >= line.size() || (line[i] != ' ' && line[i] != '\t')) {
    return false;
  }
  while (i < line.size() && (line[i] == ' ' || line[i] == '\t')) {
    ++i;
  }
  return i < line.size();
}

}  // namespace

bool ParsePrometheusText(std::string_view text, MetricFamilyMap* out, std::string* error) {
  out->clear();
  size_t pos = 0;
  int line_no = 0;
  while (pos < text.size()) {
    size_t nl = text.find('\n', pos);
    std::string_view raw =
        (nl == std::string_view::npos) ? text.substr(pos) : text.substr(pos, nl - pos);
    pos = (nl == std::string_view::npos) ? text.size() : nl + 1;
    ++line_no;

    std::string_view line = TrimSpaces(raw);
    if (line.empty()) {
      continue;
    }
    if (line[0] == '#') {
      std::string_view rest = TrimSpaces(line.substr(1));
      if (rest.rfind("HELP", 0) == 0 && (rest.size() == 4 || rest[4] == ' ' || rest[4] == '\t')) {
        std::string_view body = TrimSpaces(rest.substr(4));
        size_t sp = body.find_first_of(" \t");
        if (sp == std::string_view::npos) {
          if (error != nullptr) {
            *error = "line " + std::to_string(line_no) + ": malformed HELP";
          }
          return false;
        }
        std::string name(body.substr(0, sp));
        std::string help(TrimSpaces(body.substr(sp + 1)));
        auto& fam = (*out)[name];
        fam.name = name;
        fam.help = std::move(help);
      } else if (rest.rfind("TYPE", 0) == 0 &&
                 (rest.size() == 4 || rest[4] == ' ' || rest[4] == '\t')) {
        std::string_view body = TrimSpaces(rest.substr(4));
        size_t sp = body.find_first_of(" \t");
        if (sp == std::string_view::npos) {
          if (error != nullptr) {
            *error = "line " + std::to_string(line_no) + ": malformed TYPE";
          }
          return false;
        }
        std::string name(body.substr(0, sp));
        std::string type(TrimSpaces(body.substr(sp + 1)));
        auto& fam = (*out)[name];
        fam.name = name;
        fam.type = std::move(type);
      }
      continue;
    }
    if (!ValidateSampleLine(line)) {
      if (error != nullptr) {
        *error =
            "line " + std::to_string(line_no) + ": invalid metric sample: " + std::string(line);
      }
      return false;
    }
    std::string fam_name = ExtractSampleFamily(line, *out);
    auto& fam = (*out)[fam_name];
    if (fam.name.empty()) {
      fam.name = fam_name;
    }
    fam.sample_lines.emplace_back(line);
  }
  return true;
}

bool MergeMetricFamilies(MetricFamilyMap* target, const MetricFamilyMap& snapshot,
                         std::string* error) {
  for (const auto& [name, fam] : snapshot) {
    auto it = target->find(name);
    if (it != target->end()) {
      if (it->second.type != fam.type || it->second.help != fam.help) {
        if (error != nullptr) {
          *error = "指标 \"" + name + "\" 在不同容器中的定义不一致";
        }
        return false;
      }
      it->second.sample_lines.insert(it->second.sample_lines.end(), fam.sample_lines.begin(),
                                     fam.sample_lines.end());
    } else {
      (*target)[name] = fam;
    }
  }
  return true;
}

std::string FormatPrometheusText(const MetricFamilyMap& families) {
  std::ostringstream out;
  for (const auto& [name, fam] : families) {
    if (!fam.help.empty()) {
      out << "# HELP " << name << " " << fam.help << "\n";
    }
    if (!fam.type.empty()) {
      out << "# TYPE " << name << " " << fam.type << "\n";
    }
    for (const auto& line : fam.sample_lines) {
      out << line << "\n";
    }
  }
  return out.str();
}

}  // namespace rose::runsc
