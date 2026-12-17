#ifndef POCO_NOTIFICATION_QUEUE_H_INCLUDED
#define POCO_NOTIFICATION_QUEUE_H_INCLUDED

#include <Poco/Notification.h>

#include <condition_variable>
#include <deque>
#include <mutex>

namespace Poco {

class NotificationQueue {
 public:
  void enqueueNotification(Notification* pNotification) {
    {
      std::lock_guard<std::mutex> lock(mu_);
      queue_.push_back(pNotification);
    }
    cv_.notify_one();
  }

  void enqueueUrgentNotification(Notification* pNotification) {
    {
      std::lock_guard<std::mutex> lock(mu_);
      queue_.push_front(pNotification);
    }
    cv_.notify_one();
  }

  Notification* waitDequeueNotification() {
    std::unique_lock<std::mutex> lock(mu_);
    cv_.wait(lock, [this]() { return !queue_.empty(); });
    Notification* n = queue_.front();
    queue_.pop_front();
    return n;
  }

 private:
  std::mutex mu_;
  std::condition_variable cv_;
  std::deque<Notification*> queue_;
};

}  // namespace Poco

#endif  // POCO_NOTIFICATION_QUEUE_H_INCLUDED
