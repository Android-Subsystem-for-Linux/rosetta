#ifndef POCO_THREAD_H_INCLUDED
#define POCO_THREAD_H_INCLUDED

#include <Poco/Runnable.h>

#include <thread>

namespace Poco {

class Thread {
 public:
  Thread() = default;
  virtual ~Thread() {
    join();
  }
  Thread(const Thread&) = delete;
  Thread& operator=(const Thread&) = delete;

  void start(Runnable& target) {
    join();
    thread_ = std::thread([&target]() { target.run(); });
  }

  void join() {
    if (thread_.joinable())
      thread_.join();
  }

 private:
  std::thread thread_;
};

}  // namespace Poco

#endif  // POCO_THREAD_H_INCLUDED
