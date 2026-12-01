#pragma once

#include <cstdint>
#include <functional>
#include <memory>
#include <string>
#include <string_view>
#include <vector>

#include "platform/cancel.hpp"
#include "rosetta/runsc/runsc.pb.h"

namespace rose::grpc {

// Standard gRPC canonical status codes used by RunscEdge.
enum class StatusCode : int {
  kOk = 0,
  kCancelled = 1,
  kInvalidArgument = 3,
  kAlreadyExists = 6,
  kAborted = 10,
  kUnimplemented = 12,
  kInternal = 13,
  kUnavailable = 14,
  kUnauthenticated = 16,
};

struct Status {
  StatusCode code = StatusCode::kOk;
  std::string message;

  bool ok() const {
    return code == StatusCode::kOk;
  }
  static Status Ok() {
    return {StatusCode::kOk, ""};
  }
  static Status Error(StatusCode c, std::string msg) {
    return {c, std::move(msg)};
  }
};

// One bidirectional streaming RPC for /rosetta.runsc.RunscEdge/Attach.
class AttachStream {
 public:
  virtual ~AttachStream() = default;

  virtual const std::vector<std::string>& tokens() const = 0;
  virtual std::shared_ptr<platform::CancelToken> cancel_token() const = 0;

  // Reads the next UpFrame. Returns false with error == "EOF" on clean client half-close.
  virtual bool Recv(rosetta::runsc::UpFrame* frame, std::string* error) = 0;

  // Sends one DownFrame. Safe to call concurrently from the stdin pump thread.
  virtual bool Send(const rosetta::runsc::DownFrame& frame, std::string* error) = 0;
};

using AttachHandler = std::function<Status(AttachStream&)>;

// Minimal h2c (HTTP/2 prior-knowledge) gRPC server hosting RunscEdge/Attach.
class Server {
 public:
  Server();
  ~Server();

  Server(const Server&) = delete;
  Server& operator=(const Server&) = delete;

  bool Start(uint16_t port, AttachHandler handler, std::string* error);
  uint16_t bound_port() const;

  // Stops accepting new connections and waits for active streams to finish sending trailers.
  void GracefulStop();
  // Immediately aborts active connections and joins all threads.
  void Stop();

 private:
  struct Impl;
  std::unique_ptr<Impl> impl_;
};

// Percent-encodes a gRPC status message per gRPC over HTTP/2 spec.
std::string EncodeGrpcMessage(std::string_view message);

}  // namespace rose::grpc
