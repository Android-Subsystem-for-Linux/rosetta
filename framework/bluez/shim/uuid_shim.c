// Clean-room Bluetooth Core Spec UUID helpers implementing bluetooth/uuid.h.
#include <bluetooth/uuid.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>

static const uint8_t kBaseUuid[16] = {
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0x80, 0x5F, 0x9B, 0x34, 0xFB,
};

int bt_uuid16_create(bt_uuid_t* u, uint16_t v) {
  if (!u)
    return -EINVAL;
  *u = (bt_uuid_t){.type = BT_UUID16, .value.u16 = v};
  return 0;
}

int bt_uuid32_create(bt_uuid_t* u, uint32_t v) {
  if (!u)
    return -EINVAL;
  *u = (bt_uuid_t){.type = BT_UUID32, .value.u32 = v};
  return 0;
}

int bt_uuid128_create(bt_uuid_t* u, uint128_t v) {
  if (!u)
    return -EINVAL;
  *u = (bt_uuid_t){.type = BT_UUID128, .value.u128 = v};
  return 0;
}

int bt_uuid_len(const bt_uuid_t* u) {
  if (!u)
    return 0;
  if (u->type == BT_UUID16)
    return 2;
  if (u->type == BT_UUID32)
    return 4;
  return (u->type == BT_UUID128) ? 16 : 0;
}

void bt_uuid_to_uuid128(const bt_uuid_t* src, bt_uuid_t* dst) {
  if (!src || !dst)
    return;
  uint128_t out;
  if (src->type == BT_UUID128) {
    out = src->value.u128;
  } else {
    memcpy(out.data, kBaseUuid, 16);
    uint32_t v = (src->type == BT_UUID16)   ? src->value.u16
                 : (src->type == BT_UUID32) ? src->value.u32
                                            : 0u;
    out.data[0] = (uint8_t)(v >> 24);
    out.data[1] = (uint8_t)(v >> 16);
    out.data[2] = (uint8_t)(v >> 8);
    out.data[3] = (uint8_t)v;
  }
  bt_uuid128_create(dst, out);
}

int bt_uuid_cmp(const bt_uuid_t* u1, const bt_uuid_t* u2) {
  if (!u1 || !u2)
    return (u1 == u2) ? 0 : (u1 ? 1 : -1);
  bt_uuid_t a, b;
  bt_uuid_to_uuid128(u1, &a);
  bt_uuid_to_uuid128(u2, &b);
  return memcmp(a.value.u128.data, b.value.u128.data, 16);
}

void bt_uuid_to_le(const bt_uuid_t* src, void* dst) {
  if (!src || !dst)
    return;
  uint8_t* o = (uint8_t*)dst;
  if (src->type == BT_UUID16) {
    o[0] = (uint8_t)src->value.u16;
    o[1] = (uint8_t)(src->value.u16 >> 8);
  } else if (src->type == BT_UUID32) {
    o[0] = (uint8_t)src->value.u32;
    o[1] = (uint8_t)(src->value.u32 >> 8);
    o[2] = (uint8_t)(src->value.u32 >> 16);
    o[3] = (uint8_t)(src->value.u32 >> 24);
  } else if (src->type == BT_UUID128) {
    bswap_128(&src->value.u128, o);
  }
}

int bt_uuid_to_string(const bt_uuid_t* u, char* str, size_t n) {
  if (!u || !str || n == 0)
    return -EINVAL;
  bt_uuid_t u128;
  bt_uuid_to_uuid128(u, &u128);
  const uint8_t* b = u128.value.u128.data;
  int w = snprintf(str, n, "%02x%02x%02x%02x-%02x%02x-%02x%02x-%02x%02x-%02x%02x%02x%02x%02x%02x",
                   b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12],
                   b[13], b[14], b[15]);
  return (w < 0 || (size_t)w >= n) ? -ENOMEM : 0;
}
