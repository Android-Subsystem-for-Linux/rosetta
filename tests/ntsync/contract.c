#define _GNU_SOURCE
#include <fcntl.h>
#include <linux/ntsync.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <time.h>
#include "kselftest_harness.h"

struct waiting {
    int device;
    struct ntsync_wait_args args;
    int result, error;
};

static uint64_t now_ns(clockid_t clock)
{
    struct timespec value;
    clock_gettime(clock, &value);
    return (uint64_t)value.tv_sec * 1000000000 + value.tv_nsec;
}

static void *wait_thread(void *data)
{
    struct waiting *w = data;
    w->result = ioctl(w->device, NTSYNC_IOC_WAIT_ANY, &w->args);
    w->error = errno;
    return NULL;
}

static struct waiting waiting_on(int device, int *object)
{
    struct waiting w = {.device = device};
    w.args.timeout = UINT64_MAX;
    w.args.objs = (uintptr_t)object;
    w.args.count = 1;
    w.args.owner = 123;
    w.args.index = UINT32_MAX;
    return w;
}

static int join_thread(pthread_t thread)
{
    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline);
    deadline.tv_sec += 3;
    return pthread_timedjoin_np(thread, NULL, &deadline);
}

static void ignore_signal(int number) { (void)number; }

TEST(close_during_wait)
{
    int dev = open("/dev/ntsync", O_RDONLY | O_CLOEXEC);
    struct ntsync_event_args args = {0};
    int event = ioctl(dev, NTSYNC_IOC_CREATE_EVENT, &args);
    int signal_fd = dup(event);
    pthread_t thread;
    __u32 previous;
    ASSERT_GE(dev, 0);
    ASSERT_GE(event, 0);
    ASSERT_GE(signal_fd, 0);
    struct waiting w = waiting_on(dev, &event);
    ASSERT_EQ(0, pthread_create(&thread, NULL, wait_thread, &w));
    usleep(100000);
    ASSERT_EQ(EBUSY, pthread_tryjoin_np(thread, NULL));
    ASSERT_EQ(0, close(event));
    ASSERT_EQ(0, close(dev));
    ASSERT_EQ(0, ioctl(signal_fd, NTSYNC_IOC_EVENT_SET, &previous));
    ASSERT_EQ(0, join_thread(thread));
    EXPECT_EQ(0, w.result);
    EXPECT_EQ(0U, w.args.index);
    close(signal_fd);
}

TEST(signal_interrupt_and_restart)
{
    struct sigaction action = {.sa_handler = ignore_signal};
    sigemptyset(&action.sa_mask);
    ASSERT_EQ(0, sigaction(SIGUSR1, &action, NULL));
    int dev = open("/dev/ntsync", O_RDONLY | O_CLOEXEC);
    struct ntsync_event_args args = {0};
    int event = ioctl(dev, NTSYNC_IOC_CREATE_EVENT, &args);
    ASSERT_GE(dev, 0);
    ASSERT_GE(event, 0);
    struct waiting w = waiting_on(dev, &event);
    pthread_t thread;
    ASSERT_EQ(0, pthread_create(&thread, NULL, wait_thread, &w));
    usleep(100000);
    ASSERT_EQ(0, pthread_kill(thread, SIGUSR1));
    ASSERT_EQ(0, join_thread(thread));
    EXPECT_EQ(-1, w.result);
    EXPECT_EQ(EINTR, w.error);
    EXPECT_EQ(UINT32_MAX, w.args.index);
    action.sa_flags = SA_RESTART;
    ASSERT_EQ(0, sigaction(SIGUSR1, &action, NULL));
    w = waiting_on(dev, &event);
    ASSERT_EQ(0, pthread_create(&thread, NULL, wait_thread, &w));
    usleep(100000);
    ASSERT_EQ(0, pthread_kill(thread, SIGUSR1));
    usleep(100000);
    EXPECT_EQ(EBUSY, pthread_tryjoin_np(thread, NULL));
    __u32 previous;
    ASSERT_EQ(0, ioctl(event, NTSYNC_IOC_EVENT_SET, &previous));
    ASSERT_EQ(0, join_thread(thread));
    EXPECT_EQ(0, w.result);
    EXPECT_EQ(0U, w.args.index);
    close(event);
    close(dev);
}

TEST(copy_out_fault_commits_acquisition)
{
    int dev = open("/dev/ntsync", O_RDONLY | O_CLOEXEC);
    struct ntsync_sem_args sem_args = {.count = 1, .max = 1};
    int sem = ioctl(dev, NTSYNC_IOC_CREATE_SEM, &sem_args);
    ASSERT_GE(dev, 0);
    ASSERT_GE(sem, 0);
    size_t page = sysconf(_SC_PAGESIZE);
    struct ntsync_wait_args *args = mmap(NULL, page, PROT_READ | PROT_WRITE,
                                       MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    ASSERT_NE(MAP_FAILED, args);
    args->timeout = 0;
    args->objs = (uintptr_t)&sem;
    args->count = 1;
    args->owner = 1;
    args->index = UINT32_MAX;
    ASSERT_EQ(0, mprotect(args, page, PROT_READ));
    EXPECT_EQ(-1, ioctl(dev, NTSYNC_IOC_WAIT_ANY, args));
    EXPECT_EQ(EFAULT, errno);
    EXPECT_EQ(UINT32_MAX, args->index);
    ASSERT_EQ(0, ioctl(sem, NTSYNC_IOC_SEM_READ, &sem_args));
    EXPECT_EQ(0U, sem_args.count);
    ASSERT_EQ(0, mprotect(args, page, PROT_READ | PROT_WRITE));
    args->timeout = 1;
    ASSERT_EQ(0, mprotect(args, page, PROT_READ));
    EXPECT_EQ(-1, ioctl(sem, NTSYNC_IOC_SEM_RELEASE, args));
    EXPECT_EQ(EFAULT, errno);
    ASSERT_EQ(0, ioctl(sem, NTSYNC_IOC_SEM_READ, &sem_args));
    EXPECT_EQ(1U, sem_args.count);
    munmap(args, page);
    close(sem);
    close(dev);
}

TEST(clock_and_invalid_waits)
{
    int dev = open("/dev/ntsync", O_RDONLY | O_CLOEXEC);
    struct ntsync_sem_args sem_args = {.count = 0, .max = 1};
    int sem = ioctl(dev, NTSYNC_IOC_CREATE_SEM, &sem_args);
    ASSERT_GE(dev, 0);
    ASSERT_GE(sem, 0);
    struct waiting w = waiting_on(dev, &sem);
    w.args.flags = NTSYNC_WAIT_REALTIME;
    w.args.timeout = now_ns(CLOCK_REALTIME) + 20000000;
    uint64_t start = now_ns(CLOCK_MONOTONIC);
    EXPECT_EQ(-1, ioctl(dev, NTSYNC_IOC_WAIT_ANY, &w.args));
    EXPECT_EQ(ETIMEDOUT, errno);
    EXPECT_GE(now_ns(CLOCK_MONOTONIC) - start, 15000000U);
    EXPECT_EQ(UINT32_MAX, w.args.index);
    w.args.flags = 2;
    EXPECT_EQ(-1, ioctl(dev, NTSYNC_IOC_WAIT_ANY, &w.args));
    EXPECT_EQ(EINVAL, errno);
    w.args.flags = 0;
    w.args.pad = 1;
    EXPECT_EQ(-1, ioctl(dev, NTSYNC_IOC_WAIT_ALL, &w.args));
    EXPECT_EQ(EINVAL, errno);
    w.args.pad = 0;
    w.args.count = NTSYNC_MAX_WAIT_COUNT + 1;
    EXPECT_EQ(-1, ioctl(dev, NTSYNC_IOC_WAIT_ANY, &w.args));
    EXPECT_EQ(EINVAL, errno);
    int duplicate[2] = {sem, dup(sem)};
    ASSERT_GE(duplicate[1], 0);
    w.args.count = 2;
    w.args.objs = (uintptr_t)duplicate;
    EXPECT_EQ(-1, ioctl(dev, NTSYNC_IOC_WAIT_ALL, &w.args));
    EXPECT_EQ(EINVAL, errno);
    close(duplicate[1]);
    close(sem);
    close(dev);
}

TEST(scm_rights_retains_instance)
{
    int dev = open("/dev/ntsync", O_RDONLY | O_CLOEXEC);
    struct ntsync_sem_args args = {.count = 1, .max = 1};
    int sem = ioctl(dev, NTSYNC_IOC_CREATE_SEM, &args);
    int sockets[2];
    ASSERT_GE(dev, 0);
    ASSERT_GE(sem, 0);
    ASSERT_EQ(0, socketpair(AF_UNIX, SOCK_SEQPACKET, 0, sockets));
    pid_t child = fork();
    ASSERT_GE(child, 0);
    if (!child) {
        close(sockets[0]);
        close(dev);
        close(sem);
        char control[CMSG_SPACE(2*sizeof(int))] = {0}, marker;
        struct iovec vec = {.iov_base = &marker, .iov_len = 1};
        struct msghdr msg = {.msg_iov = &vec, .msg_iovlen = 1,
                             .msg_control = control, .msg_controllen = sizeof(control)};
        if (recvmsg(sockets[1], &msg, 0) != 1) _exit(1);
        struct cmsghdr *cmsg = CMSG_FIRSTHDR(&msg);
        if (!cmsg || cmsg->cmsg_type != SCM_RIGHTS) _exit(2);
        int received[2];
        memcpy(received, CMSG_DATA(cmsg), sizeof(received));
        struct ntsync_wait_args wait = {.timeout = 0, .objs = (uintptr_t)&received[1],
                                       .count = 1, .owner = 23};
        if (ioctl(received[0], NTSYNC_IOC_WAIT_ANY, &wait)) _exit(3);
        int unrelated = open("/dev/ntsync", O_RDONLY | O_CLOEXEC);
        if (ioctl(unrelated, NTSYNC_IOC_WAIT_ANY, &wait) != -1 || errno != EINVAL) _exit(4);
        _exit(0);
    }
    close(sockets[1]);
    int descriptors[2] = {dev, sem};
    char control[CMSG_SPACE(sizeof(descriptors))] = {0}, marker = 1;
    struct iovec vec = {.iov_base = &marker, .iov_len = 1};
    struct msghdr msg = {.msg_iov = &vec, .msg_iovlen = 1,
                         .msg_control = control, .msg_controllen = sizeof(control)};
    struct cmsghdr *cmsg = CMSG_FIRSTHDR(&msg);
    cmsg->cmsg_level = SOL_SOCKET;
    cmsg->cmsg_type = SCM_RIGHTS;
    cmsg->cmsg_len = CMSG_LEN(sizeof(descriptors));
    memcpy(CMSG_DATA(cmsg), descriptors, sizeof(descriptors));
    ASSERT_EQ(1, sendmsg(sockets[0], &msg, 0));
    close(dev);
    close(sem);
    int status;
    ASSERT_EQ(child, waitpid(child, &status, 0));
    ASSERT_TRUE(WIFEXITED(status));
    EXPECT_EQ(0, WEXITSTATUS(status));
    close(sockets[0]);
}

TEST_HARNESS_MAIN
