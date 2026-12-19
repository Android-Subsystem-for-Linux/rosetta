// Clean-room Bluetooth SIG assigned GATT UUID constants and bt_uuid_t helpers.
#pragma once

#include <bluetooth/bluetooth.h>
#include <stddef.h>
#include <stdint.h>

#define MAX_LEN_UUID_STR 37

// Bluetooth SIG Assigned Numbers (16-bit GATT Declarations & Descriptors).
#define GATT_PRIM_SVC_UUID 0x2800
#define GATT_SND_SVC_UUID 0x2801
#define GATT_INCLUDE_UUID 0x2802
#define GATT_CHARAC_UUID 0x2803

#define GATT_CHARAC_EXT_PROPER_UUID 0x2900
#define GATT_CHARAC_USER_DESC_UUID 0x2901
#define GATT_CLIENT_CHARAC_CFG_UUID 0x2902
#define GATT_SERVER_CHARAC_CFG_UUID 0x2903
#define GATT_CHARAC_FMT_UUID 0x2904
#define GATT_CHARAC_AGREG_FMT_UUID 0x2905

#define GATT_CHARAC_CLI_FEAT 0x2B29
#define GATT_CHARAC_DB_HASH 0x2B2A
#define GATT_CHARAC_SERVER_FEAT 0x2B3A

typedef struct {
  enum {
    BT_UUID_UNSPEC = 0,
    BT_UUID16 = 16,
    BT_UUID32 = 32,
    BT_UUID128 = 128,
  } type;
  union {
    uint16_t u16;
    uint32_t u32;
    uint128_t u128;
  } value;
} bt_uuid_t;

int bt_uuid16_create(bt_uuid_t* btuuid, uint16_t value);
int bt_uuid32_create(bt_uuid_t* btuuid, uint32_t value);
int bt_uuid128_create(bt_uuid_t* btuuid, uint128_t value);

int bt_uuid_cmp(const bt_uuid_t* u1, const bt_uuid_t* u2);
int bt_uuid_len(const bt_uuid_t* uuid);
void bt_uuid_to_uuid128(const bt_uuid_t* src, bt_uuid_t* dst);
void bt_uuid_to_le(const bt_uuid_t* src, void* dst);
int bt_uuid_to_string(const bt_uuid_t* uuid, char* str, size_t n);
