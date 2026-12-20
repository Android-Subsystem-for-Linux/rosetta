// Clean-room Linux Bluetooth UAPI and byte-order definitions for LGPL shared ATT/GATT modules.
#pragma once

#include <stdint.h>
#include <string.h>
#include <sys/socket.h>

#ifndef AF_BLUETOOTH
#define AF_BLUETOOTH 31
#endif

#ifndef BTPROTO_L2CAP
#define BTPROTO_L2CAP 0
#endif

#ifndef SOL_L2CAP
#define SOL_L2CAP 6
#endif

#ifndef SOL_BLUETOOTH
#define SOL_BLUETOOTH 274
#endif

#ifndef BDADDR_BREDR
#define BDADDR_BREDR 0x00
#endif

#ifndef BT_SECURITY
#define BT_SECURITY 4
#endif

#ifndef BT_SECURITY_LOW
#define BT_SECURITY_LOW 1
#endif

#ifndef BT_SNDMTU
#define BT_SNDMTU 12
#endif

struct bt_security {
  uint8_t level;
  uint8_t key_size;
};

typedef struct {
  uint8_t b[6];
} __attribute__((packed)) bdaddr_t;

typedef struct {
  uint8_t b[3];
} __attribute__((packed)) uint24_t;

typedef struct {
  uint8_t data[16];
} uint128_t;

static inline void bswap_128(const void* src, void* dst) {
  const uint8_t* s = (const uint8_t*)src;
  uint8_t* d = (uint8_t*)dst;
  uint8_t tmp[16];
  for (int i = 0; i < 16; ++i) {
    tmp[i] = s[15 - i];
  }
  memcpy(d, tmp, 16);
}
