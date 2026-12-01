#include "cli/flags.hpp"

#include <sstream>
#include <string>
#include <utility>
#include <vector>

namespace rose::cli {

namespace {

bool IsHelpToken(const std::string& token) {
  return token == "-h" || token == "-help" || token == "--help";
}

bool ParseBoolValue(const std::string& raw, bool* out) {
  if (raw == "1" || raw == "t" || raw == "T" || raw == "true" || raw == "TRUE" || raw == "True") {
    *out = true;
    return true;
  }
  if (raw == "0" || raw == "f" || raw == "F" || raw == "false" || raw == "FALSE" ||
      raw == "False") {
    *out = false;
    return true;
  }
  return false;
}

}  // namespace

FlagSet::FlagSet(std::string name) : name_(std::move(name)), app_(name_) {
  app_.set_help_flag();
  app_.allow_extras(false);
}

void FlagSet::AddBool(const std::string& name, bool* target, const std::string& description) {
  app_.add_flag("--" + name, *target, description)->take_last();
  options_.push_back({name, /*is_bool=*/true, description});
}

void FlagSet::AddString(const std::string& name, std::string* target,
                        const std::string& description) {
  app_.add_option("--" + name, *target, description)->allow_extra_args(false)->take_last();
  options_.push_back({name, /*is_bool=*/false, description});
}

void FlagSet::AddInt64(const std::string& name, int64_t* target, const std::string& description) {
  app_.add_option("--" + name, *target, description)->allow_extra_args(false)->take_last();
  options_.push_back({name, /*is_bool=*/false, description});
}

void FlagSet::AddFunc(const std::string& name, const std::string& description,
                      std::function<std::string(const std::string&)> callback) {
  app_.add_option(
          "--" + name,
          [this, name, cb = std::move(callback)](const CLI::results_t& res) {
            for (const auto& value : res) {
              std::string err = cb(value);
              if (!err.empty()) {
                callback_errors_.push_back("invalid value \"" + value + "\" for flag -" + name +
                                           ": " + err);
              }
            }
            return true;
          },
          description, false)
      ->expected(1)
      ->allow_extra_args(false)
      ->take_all();
  options_.push_back({name, /*is_bool=*/false, description});
}

const FlagSet::OptionMeta* FlagSet::FindOption(const std::string& name) const {
  for (const auto& opt : options_) {
    if (opt.name == name) {
      return &opt;
    }
  }
  return nullptr;
}

std::string FlagSet::FormatDefaults() const {
  std::ostringstream out;
  for (const auto& opt : options_) {
    out << "  --" << opt.name;
    if (!opt.description.empty()) {
      out << "\n        " << opt.description;
    }
    out << "\n";
  }
  return out.str();
}

ParseStatus FlagSet::Parse(const std::vector<std::string>& args, const std::string& usage,
                           std::ostream* help_out, std::vector<std::string>* positional,
                           std::string* error) {
  callback_errors_.clear();
  if (positional != nullptr) {
    positional->clear();
  }

  // Split leading option tokens from positional tail using Go flag.FlagSet termination rules
  // and normalize single-dash long flags (-foo -> --foo) before feeding CLI11.
  std::vector<std::string> flag_tokens;
  size_t i = 0;
  while (i < args.size()) {
    const std::string& tok = args[i];
    if (tok.size() < 2 || tok[0] != '-') {
      break;
    }
    if (tok == "--") {
      ++i;
      break;
    }
    if (IsHelpToken(tok)) {
      if (help_out != nullptr) {
        *help_out << "用法: " << usage << "\n" << FormatDefaults();
      }
      return ParseStatus::kHelp;
    }

    size_t prefix = (tok.size() >= 2 && tok[1] == '-') ? 2 : 1;
    std::string body = tok.substr(prefix);
    size_t eq = body.find('=');
    std::string opt_name = (eq == std::string::npos) ? body : body.substr(0, eq);
    const OptionMeta* meta = FindOption(opt_name);
    if (meta == nullptr) {
      if (error != nullptr) {
        *error = name_ + ": flag provided but not defined: -" + opt_name;
      }
      return ParseStatus::kError;
    }

    if (meta->is_bool) {
      if (eq != std::string::npos) {
        bool val = false;
        std::string raw = body.substr(eq + 1);
        if (!ParseBoolValue(raw, &val)) {
          if (error != nullptr) {
            *error = name_ + ": invalid boolean value \"" + raw + "\" for -" + opt_name;
          }
          return ParseStatus::kError;
        }
        flag_tokens.push_back("--" + opt_name + "=" + (val ? "true" : "false"));
      } else {
        flag_tokens.push_back("--" + opt_name);
      }
      ++i;
      continue;
    }

    if (eq != std::string::npos) {
      flag_tokens.push_back("--" + opt_name);
      flag_tokens.push_back(body.substr(eq + 1));
      ++i;
      continue;
    }
    if (i + 1 >= args.size()) {
      if (error != nullptr) {
        *error = name_ + ": flag needs an argument: -" + opt_name;
      }
      return ParseStatus::kError;
    }
    flag_tokens.push_back("--" + opt_name);
    flag_tokens.push_back(args[i + 1]);
    i += 2;
  }

  if (!flag_tokens.empty()) {
    // CLI11::parse(std::vector<std::string>) expects reversed order unless passed as char**.
    std::vector<char*> argv;
    argv.reserve(flag_tokens.size() + 1);
    std::string prog = name_;
    argv.push_back(prog.data());
    for (auto& t : flag_tokens) {
      argv.push_back(t.data());
    }
    try {
      app_.parse(static_cast<int>(argv.size()), argv.data());
    } catch (const CLI::ParseError& e) {
      if (error != nullptr) {
        *error = name_ + ": " + e.what();
      }
      return ParseStatus::kError;
    }
  }

  if (!callback_errors_.empty()) {
    if (error != nullptr) {
      *error = name_ + ": " + callback_errors_.front();
    }
    return ParseStatus::kError;
  }

  if (positional != nullptr) {
    positional->assign(args.begin() + static_cast<std::ptrdiff_t>(i), args.end());
  }
  return ParseStatus::kOk;
}

}  // namespace rose::cli
