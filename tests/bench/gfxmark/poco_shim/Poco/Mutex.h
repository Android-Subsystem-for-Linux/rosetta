#ifndef POCO_MUTEX_H_INCLUDED
#define POCO_MUTEX_H_INCLUDED

#include <mutex>

namespace Poco {

class Mutex {
 public:
  void lock() {
    mu_.lock();
  }
  void unlock() {
    mu_.unlock();
  }

 private:
  std::recursive_mutex mu_;
};

template <class M>
class ScopedLock {
 public:
  explicit ScopedLock(M& mutex) : mutex_(mutex) {
    mutex_.lock();
  }
  ~ScopedLock() {
    mutex_.unlock();
  }
  ScopedLock(const ScopedLock&) = delete;
  ScopedLock& operator=(const ScopedLock&) = delete;

 private:
  M& mutex_;
};

}  // namespace Poco

#endif  // POCO_MUTEX_H_INCLUDED
