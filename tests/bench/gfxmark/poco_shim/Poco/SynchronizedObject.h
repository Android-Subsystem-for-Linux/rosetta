#ifndef POCO_SYNCHRONIZED_OBJECT_H_INCLUDED
#define POCO_SYNCHRONIZED_OBJECT_H_INCLUDED

#include <condition_variable>
#include <mutex>

namespace Poco {

class SynchronizedObject {
 public:
  void lock() {
    mu_.lock();
  }
  void unlock() {
    mu_.unlock();
  }

  void wait() {
    std::unique_lock<std::mutex> lock(mu_, std::adopt_lock);
    cv_.wait(lock);
    lock.release();
  }

  void notify() {
    cv_.notify_one();
  }

 private:
  std::mutex mu_;
  std::condition_variable cv_;
};

}  // namespace Poco

#endif  // POCO_SYNCHRONIZED_OBJECT_H_INCLUDED
