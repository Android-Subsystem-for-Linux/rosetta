// Clean-room Linux Bluetooth L2CAP UAPI structures for LGPL shared ATT/GATT modules.
#pragma once

#include <bluetooth/bluetooth.h>
#include <stdint.h>
#include <sys/socket.h>

#ifndef L2CAP_OPTIONS
#define L2CAP_OPTIONS 0x01
#endif

struct sockaddr_l2 {
  sa_family_t l2_family;
  unsigned short l2_psm;
  bdaddr_t l2_bdaddr;
  unsigned short l2_cid;
  uint8_t l2_bdaddr_type;
};

struct l2cap_options {
  uint16_t omtu;
  uint16_t imtu;
  uint16_t flush_to;
  uint8_t mode;
  uint8_t fcs;
  uint8_t max_tx;
  uint16_t txwin_size;
};
