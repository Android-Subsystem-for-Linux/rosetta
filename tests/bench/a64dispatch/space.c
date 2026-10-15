#define _GNU_SOURCE
#include <errno.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
static long status(const char *key) {
  FILE *f = fopen("/proc/self/status", "r");
  char line[256];
  long v = -1;
  while (fgets(line, sizeof(line), f))
    if (!strncmp(line, key, strlen(key))) {
      v = strtol(line + strlen(key), NULL, 10);
      break;
    }
  fclose(f);
  return v;
}
static size_t resident_pages(void *base, size_t bytes) {
  unsigned char vector[4096];
  size_t pages = (bytes + 4095) / 4096, resident = 0;
  for (size_t offset = 0; offset < pages; offset += sizeof(vector)) {
    size_t count = pages - offset;
    if (count > sizeof(vector))
      count = sizeof(vector);
    if (mincore((char *)base + offset * 4096, count * 4096, vector)) {
      perror("mincore");
      exit(2);
    }
    for (size_t i = 0; i < count; i++)
      resident += vector[i] & 1;
  }
  return resident;
}
int main(void) {
  if (getpagesize() != 4096) {
    fputs("This experiment requires 4 KiB host pages.\n", stderr);
    return 2;
  }
  const uint64_t gib = 1ULL << 30;
  for (unsigned w = 0; w < 2; w++) {
    uint64_t bytes = (w ? 64 : 256) * gib;
    void *guest =
        mmap(NULL, bytes, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    printf("{\"guest_gib\":%" PRIu64 ",\"guest_ok\":%d}\n", bytes / gib,
           guest != MAP_FAILED);
    for (unsigned scale = 1; scale <= 8; scale *= 2) {
      errno = 0;
      void *p = mmap(NULL, bytes * scale, PROT_READ | PROT_WRITE,
                     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
      printf("{\"guest_gib\":%" PRIu64
             ",\"table_scale\":%u,\"table_ok\":%d,\"errno\":%d}\n",
             bytes / gib, scale, p != MAP_FAILED, errno);
      if (p != MAP_FAILED)
        munmap(p, bytes * scale);
    }
    if (guest != MAP_FAILED)
      munmap(guest, bytes);
  }
  for (unsigned scale = 1; scale <= 8; scale *= 2) {
    if (scale == 4)
      continue;
    for (unsigned s = 0; s < 3; s++) {
      size_t stride = s == 0   ? 4
                      : s == 1 ? 4096
                               : 1048576,
             n = 4096, bytes = ((n - 1) * stride + 4) * scale;
      long rss0 = status("VmRSS:"), pte0 = status("VmPTE:");
      void *p = mmap(NULL, bytes, PROT_READ | PROT_WRITE,
                     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
      if (p == MAP_FAILED)
        return 2;
      long rss1 = status("VmRSS:"), pte1 = status("VmPTE:");
      size_t resident0 = resident_pages(p, bytes);
      for (size_t i = 0; i < n; i++) {
        if (scale == 1)
          *(volatile uint32_t *)((char *)p + i * stride) = 0x1234;
        else
          *(volatile uint64_t *)((char *)p + i * stride * scale) = 0x12345678;
      }
      long rss2 = status("VmRSS:"), pte2 = status("VmPTE:");
      size_t resident1 = resident_pages(p, bytes);
      printf("{\"entries\":%zu,\"guest_stride\":%zu,\"scale\":%u,\"reserved_"
             "bytes\":%zu,\"reserve_rss_kib\":%ld,\"reserve_pte_kib\":%ld,"
             "\"touch_rss_kib\":%ld,\"touch_pte_kib\":%ld,"
             "\"resident_pages_before\":%zu,\"resident_pages_after\":%zu}\n",
             n, stride, scale, bytes, rss1 - rss0, pte1 - pte0, rss2 - rss1,
             pte2 - pte1, resident0, resident1);
      munmap(p, bytes);
    }
  }
  return 0;
}
