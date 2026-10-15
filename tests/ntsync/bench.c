#define _GNU_SOURCE
#include <fcntl.h>
#include <inttypes.h>
#include <linux/ntsync.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <time.h>
#include <unistd.h>

static int device, mutex;
static unsigned int counter;
static uint64_t now_ns(void)
{
    struct timespec value;
    clock_gettime(CLOCK_MONOTONIC, &value);
    return (uint64_t)value.tv_sec * 1000000000 + value.tv_nsec;
}
static void require(int result)
{
    if (result < 0) { perror("ntsync benchmark"); exit(1); }
}
static void *contend(void *unused)
{
    (void)unused;
    struct ntsync_wait_args args = {.timeout = UINT64_MAX, .objs = (uintptr_t)&mutex,
                                   .count = 1, .owner = gettid()};
    for (unsigned int i = 0; i < 2000; i++) {
        require(ioctl(device, NTSYNC_IOC_WAIT_ANY, &args));
        counter++;
        struct ntsync_mutex_args release = {.owner = args.owner};
        require(ioctl(mutex, NTSYNC_IOC_MUTEX_UNLOCK, &release));
    }
    return NULL;
}
int main(void)
{
    device = open("/dev/ntsync", O_RDONLY | O_CLOEXEC);
    require(device);
    struct ntsync_sem_args initial = {.count = 1, .max = 1};
    int sem = ioctl(device, NTSYNC_IOC_CREATE_SEM, &initial);
    require(sem);
    struct ntsync_wait_args wait = {.timeout = 0, .objs = (uintptr_t)&sem, .count = 1, .owner = 1};
    const unsigned int loops = 10000;
    uint64_t start = now_ns();
    for (unsigned int i = 0; i < loops; i++) {
        require(ioctl(device, NTSYNC_IOC_WAIT_ANY, &wait));
        __u32 count = 1;
        require(ioctl(sem, NTSYNC_IOC_SEM_RELEASE, &count));
    }
    uint64_t pair_ns = now_ns() - start;
    close(sem);
    struct ntsync_mutex_args initial_mutex = {0};
    mutex = ioctl(device, NTSYNC_IOC_CREATE_MUTEX, &initial_mutex);
    require(mutex);
    pthread_t workers[4];
    start = now_ns();
    for (unsigned int i = 0; i < 4; i++) {
        int result = pthread_create(&workers[i], NULL, contend, NULL);
        if (result) return 2;
    }
    for (unsigned int i = 0; i < 4; i++) {
        if (pthread_join(workers[i], NULL)) return 3;
    }
    uint64_t contention_ns = now_ns() - start;
    if (counter != 8000) return 4;
    printf("{\"wait_release_pairs\":%u,\"pair_elapsed_ns\":%" PRIu64
           ",\"pair_ns\":%.2f,\"contended_acquisitions\":%u,\"contended_elapsed_ns\":%" PRIu64 "}\n",
           loops, pair_ns, (double)pair_ns/loops, counter, contention_ns);
    close(mutex);
    close(device);
    return 0;
}
