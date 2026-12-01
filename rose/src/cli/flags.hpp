#pragma once

#include <CLI/CLI.hpp>
#include <cstdint>
#include <functional>
#include <ostream>
#include <string>
#include <vector>

namespace rose::cli {

enum class ParseStatus {
  kOk,
  kHelp,
  kError,
};

// Thin Go-flag-compatible wrapper around CLI11:
// - Accepts both single-dash (-flag) and double-dash (--flag) long flags, plus --flag=val.
// - Stops option scanning at the first non-option positional argument (or "--"), preserving all
//   remaining guest arguments verbatim (including "--help", "--device", empty strings, etc.).
class FlagSet {
 public:
  explicit FlagSet(std::string name);

  void AddBool(const std::string& name, bool* target, const std::string& description);
  void AddString(const std::string& name, std::string* target, const std::string& description);
  void AddInt64(const std::string& name, int64_t* target, const std::string& description);
  void AddFunc(const std::string& name, const std::string& description,
               std::function<std::string(const std::string&)> callback);

  const std::string& name() const {
    return name_;
  }
  std::string FormatDefaults() const;

  ParseStatus Parse(const std::vector<std::string>& args, const std::string& usage,
                    std::ostream* help_out, std::vector<std::string>* positional,
                    std::string* error);

 private:
  struct OptionMeta {
    std::string name;
    bool is_bool = false;
    std::string description;
  };

  const OptionMeta* FindOption(const std::string& name) const;

  std::string name_;
  CLI::App app_;
  std::vector<OptionMeta> options_;
  std::vector<std::string> callback_errors_;
};

}  // namespace rose::cli
