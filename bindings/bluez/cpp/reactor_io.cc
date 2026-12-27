// Epoll + timerfd + eventfd backend for BlueZ LGPL io.h/timeout.h using shared libc++ containers.
// Avoids stock BlueZ mainloop.c's hardcoded MAX_MAINLOOP_ENTRIES (128) FD limit.
#include "reactor_io.h"

#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/socket.h>
#include <sys/timerfd.h>
#include <sys/uio.h>
#include <unistd.h>

#include <cerrno>
#include <cstdint>
#include <deque>
#include <memory>
#include <mutex>
#include <unordered_map>
#include <utility>
#include <vector>

struct io;
using io_destroy_fn = void (*)(void*);
using io_cb_fn = bool (*)(struct io*, void*);
using timeout_fn = bool (*)(void*);
using timeout_destroy_fn = void (*)(void*);

struct IoCb {
  io_cb_fn cb = nullptr;
  io_destroy_fn destroy = nullptr;
  void* data = nullptr;
  uint64_t gen = 0;

  void clear() {
    auto d = std::exchange(destroy, nullptr);
    auto* ud = std::exchange(data, nullptr);
    cb = nullptr;
    ++gen;
    if (d)
      d(ud);
  }
};

struct io {
  int fd = -1;
  uint32_t events = 0;
  uint64_t token = 0;
  bool registered = false;
  bool close_on_destroy = false;
  IoCb read, write, disconnect;
};

struct TimeoutEntry {
  unsigned int id = 0;
  int fd = -1;
  timeout_fn cb = nullptr;
  timeout_destroy_fn destroy = nullptr;
  void* data = nullptr;
};

namespace {

constexpr uint64_t kWakeToken = 1;

int g_ep = -1, g_wake = -1;
uint64_t g_next_tok = 2;
uint64_t g_next_cb_gen = 1;
unsigned int g_next_tid = 1;

std::unordered_map<uint64_t, std::shared_ptr<io>> g_ios;
std::unordered_map<uint64_t, std::unique_ptr<TimeoutEntry>> g_timers;
std::unordered_map<unsigned int, uint64_t> g_timer_ids;

std::mutex g_post_mu;
bool g_running = false, g_stop = false;
std::deque<std::pair<bluez_reactor_task_fn, void*>> g_posts;

void wake_epoll(int fd) {
  if (fd >= 0) {
    uint64_t one = 1;
    (void)::write(fd, &one, sizeof(one));
  }
}

bool epoll_ctl_token(int op, int fd, uint32_t evs, uint64_t tok) {
  epoll_event ev{};
  ev.events = evs;
  ev.data.u64 = tok;
  return ::epoll_ctl(g_ep, op, fd, &ev) == 0;
}

bool io_mod(io* e, uint32_t evs) {
  if (!e->registered || g_ep < 0 || e->fd < 0)
    return false;
  if (!epoll_ctl_token(EPOLL_CTL_MOD, e->fd, evs, e->token))
    return false;
  e->events = evs;
  return true;
}

void io_unregister(io* e) {
  if (!e->registered)
    return;
  e->registered = false;
  // Keep `e` alive through epoll removal, callback destructors, and fd close even when
  // `g_ios` held the sole shared_ptr reference.
  auto node = g_ios.extract(e->token);
  if (g_ep >= 0 && e->fd >= 0)
    ::epoll_ctl(g_ep, EPOLL_CTL_DEL, e->fd, nullptr);
  e->write.clear();
  e->read.clear();
  e->disconnect.clear();
  if (e->close_on_destroy && e->fd >= 0)
    ::close(e->fd);
  e->fd = -1;
}

void io_fire(io* e, IoCb& slot, uint32_t flag) {
  if (!e->registered || !slot.cb)
    return;
  const uint64_t gen = slot.gen;
  if (!slot.cb(e, slot.data) && e->registered && slot.gen == gen) {
    slot.clear();
    io_mod(e, e->events & ~flag);
  }
}

void dispatch_io(std::shared_ptr<io> e, uint32_t evs) {
  if (evs & EPOLLIN)
    io_fire(e.get(), e->read, EPOLLIN);
  if ((evs & (EPOLLRDHUP | EPOLLHUP | EPOLLERR)) && e->registered) {
    e->read.clear();
    if (e->registered)
      e->write.clear();
    if (!e->registered)
      return;
    if (!e->disconnect.cb) {
      io_unregister(e.get());
      return;
    }
    io_fire(e.get(), e->disconnect, EPOLLRDHUP);
  }
  if (evs & EPOLLOUT)
    io_fire(e.get(), e->write, EPOLLOUT);
}

void timeout_destroy(uint64_t tok) {
  auto node = g_timers.extract(tok);
  if (node.empty())
    return;
  auto& e = node.mapped();
  g_timer_ids.erase(e->id);
  if (g_ep >= 0 && e->fd >= 0)
    ::epoll_ctl(g_ep, EPOLL_CTL_DEL, e->fd, nullptr);
  if (e->fd >= 0)
    ::close(e->fd);
  if (e->destroy)
    e->destroy(e->data);
}

void drain_posts() {
  for (;;) {
    std::deque<std::pair<bluez_reactor_task_fn, void*>> batch;
    {
      std::lock_guard<std::mutex> lk(g_post_mu);
      batch.swap(g_posts);
    }
    if (batch.empty())
      return;
    for (auto& [fn, ud] : batch) {
      if (fn)
        fn(ud);
    }
  }
}

bool io_set_slot(io* e, IoCb* slot, uint32_t flag, io_cb_fn cb, void* ud, io_destroy_fn d) {
  if (!e || !e->registered)
    return false;
  slot->clear();
  *slot = IoCb{cb, d, ud, ++g_next_cb_gen};
  uint32_t next = cb ? (e->events | flag) : (e->events & ~flag);
  return (next == e->events) || io_mod(e, next);
}

unsigned int add_timer_ms(uint64_t ms, timeout_fn cb, void* ud, timeout_destroy_fn d) {
  if (!cb || g_ep < 0)
    return 0;
  int tfd = ::timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK | TFD_CLOEXEC);
  if (tfd < 0)
    return 0;
  uint64_t eff = ms ? ms : 1;
  itimerspec its{};
  its.it_value = {static_cast<time_t>(eff / 1000), static_cast<long>((eff % 1000) * 1000000ULL)};
  its.it_interval = its.it_value;
  uint64_t tok = ++g_next_tok;
  if (::timerfd_settime(tfd, 0, &its, nullptr) < 0 ||
      !epoll_ctl_token(EPOLL_CTL_ADD, tfd, EPOLLIN, tok)) {
    ::close(tfd);
    return 0;
  }
  unsigned int id = g_next_tid++;
  if (!id)
    id = g_next_tid++;
  g_timers.emplace(tok, std::make_unique<TimeoutEntry>(TimeoutEntry{id, tfd, cb, d, ud}));
  g_timer_ids[id] = tok;
  return id;
}

}  // namespace

extern "C" {

int bluez_reactor_init(void) {
  std::lock_guard<std::mutex> lk(g_post_mu);
  if (g_running || g_ep >= 0)
    return -EBUSY;
  g_ep = ::epoll_create1(EPOLL_CLOEXEC);
  g_wake = (g_ep >= 0) ? ::eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC) : -1;
  if (g_ep < 0 || g_wake < 0 || !epoll_ctl_token(EPOLL_CTL_ADD, g_wake, EPOLLIN, kWakeToken)) {
    int err = -errno;
    if (g_wake >= 0)
      ::close(g_wake);
    if (g_ep >= 0)
      ::close(g_ep);
    g_wake = g_ep = -1;
    return err;
  }
  g_running = true;
  g_stop = false;
  return 0;
}

void bluez_reactor_run(void) {
  epoll_event evs[32];
  for (;;) {
    drain_posts();
    {
      std::lock_guard<std::mutex> lk(g_post_mu);
      if (g_stop)
        break;
    }
    int n = ::epoll_wait(g_ep, evs, 32, -1);
    if (n < 0) {
      if (errno == EINTR)
        continue;
      break;
    }
    for (int i = 0; i < n; ++i) {
      uint64_t tok = evs[i].data.u64;
      if (tok == kWakeToken) {
        uint64_t c = 0;
        (void)::read(g_wake, &c, sizeof(c));
        drain_posts();
      } else if (auto it = g_ios.find(tok); it != g_ios.end()) {
        dispatch_io(it->second, evs[i].events);
      } else if (auto tit = g_timers.find(tok); tit != g_timers.end()) {
        uint64_t exp = 0;
        auto* t = tit->second.get();
        if (::read(t->fd, &exp, sizeof(exp)) >= 0 && (!t->cb || !t->cb(t->data))) {
          timeout_destroy(tok);
        }
      }
    }
  }

  {
    std::lock_guard<std::mutex> lk(g_post_mu);
    g_stop = true;
  }
  drain_posts();
  while (!g_ios.empty())
    io_unregister(g_ios.begin()->second.get());
  while (!g_timers.empty())
    timeout_destroy(g_timers.begin()->first);

  std::lock_guard<std::mutex> lk(g_post_mu);
  g_running = g_stop = false;
  if (g_wake >= 0)
    ::close(g_wake);
  if (g_ep >= 0)
    ::close(g_ep);
  g_wake = g_ep = -1;
  g_posts.clear();
}

void bluez_reactor_stop(void) {
  std::lock_guard<std::mutex> lk(g_post_mu);
  g_stop = true;
  // `g_wake` is EFD_NONBLOCK; writing under `g_post_mu` prevents racing with `::close(g_wake)`
  // and FD reuse on another thread.
  wake_epoll(g_wake);
}

bool bluez_reactor_post(bluez_reactor_task_fn fn, void* data) {
  if (!fn)
    return false;
  std::lock_guard<std::mutex> lk(g_post_mu);
  if (!g_running || g_stop || g_wake < 0)
    return false;
  g_posts.emplace_back(fn, data);
  wake_epoll(g_wake);
  return true;
}

struct io* io_new(int fd) {
  if (fd < 0 || g_ep < 0)
    return nullptr;
  auto entry = std::make_shared<io>();
  entry->fd = fd;
  entry->token = ++g_next_tok;
  if (!epoll_ctl_token(EPOLL_CTL_ADD, fd, 0, entry->token))
    return nullptr;
  entry->registered = true;
  auto* raw = entry.get();
  g_ios.emplace(entry->token, std::move(entry));
  return raw;
}

void io_destroy(struct io* e) {
  if (e)
    io_unregister(e);
}
int io_get_fd(struct io* e) {
  return (e && e->fd >= 0) ? e->fd : -ENOTCONN;
}
bool io_set_close_on_destroy(struct io* e, bool v) {
  return e ? (e->close_on_destroy = v, true) : false;
}
bool io_set_ignore_errqueue(struct io*, bool) {
  return false;
}
bool io_set_read_handler(struct io* e, io_cb_fn cb, void* ud, io_destroy_fn d) {
  return io_set_slot(e, e ? &e->read : nullptr, EPOLLIN, cb, ud, d);
}
bool io_set_write_handler(struct io* e, io_cb_fn cb, void* ud, io_destroy_fn d) {
  return io_set_slot(e, e ? &e->write : nullptr, EPOLLOUT, cb, ud, d);
}
bool io_set_disconnect_handler(struct io* e, io_cb_fn cb, void* ud, io_destroy_fn d) {
  return io_set_slot(e, e ? &e->disconnect : nullptr, EPOLLRDHUP, cb, ud, d);
}

ssize_t io_send(struct io* e, const struct iovec* iov, int cnt) {
  if (!e || e->fd < 0)
    return -ENOTCONN;
  ssize_t r;
  do {
    r = ::writev(e->fd, iov, cnt);
  } while (r < 0 && errno == EINTR);
  return (r < 0) ? -errno : r;
}

bool io_shutdown(struct io* e) {
  return (e && e->fd >= 0) && ::shutdown(e->fd, SHUT_RDWR) == 0;
}
unsigned int timeout_add(unsigned int ms, timeout_fn cb, void* ud, timeout_destroy_fn d) {
  return add_timer_ms(ms, cb, ud, d);
}
unsigned int timeout_add_seconds(unsigned int s, timeout_fn cb, void* ud, timeout_destroy_fn d) {
  return add_timer_ms(static_cast<uint64_t>(s) * 1000ULL, cb, ud, d);
}
void timeout_remove(unsigned int id) {
  if (auto it = g_timer_ids.find(id); it != g_timer_ids.end()) {
    timeout_destroy(it->second);
  }
}

}  // extern "C"
