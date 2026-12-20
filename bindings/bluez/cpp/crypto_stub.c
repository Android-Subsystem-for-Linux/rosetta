// No-op crypto stub avoiding Linux AF_ALG sockets (blocked by Android SELinux).
// Both att.c and gatt-db.c explicitly treat bt_crypto_new() == NULL as optional.
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <sys/uio.h>

struct bt_crypto;

struct bt_crypto* bt_crypto_new(void) {
  return NULL;
}
struct bt_crypto* bt_crypto_ref(struct bt_crypto* c) {
  return c;
}
void bt_crypto_unref(struct bt_crypto* c) {
  (void)c;
}

bool bt_crypto_sign_att(struct bt_crypto* c, const uint8_t k[16], const uint8_t* m, uint16_t l,
                        uint32_t s, uint8_t sig[12]) {
  (void)c, (void)k, (void)m, (void)l, (void)s, (void)sig;
  return false;
}

bool bt_crypto_verify_att_sign(struct bt_crypto* c, const uint8_t k[16], const uint8_t* p,
                               uint16_t l) {
  (void)c, (void)k, (void)p, (void)l;
  return false;
}

bool bt_crypto_gatt_hash(struct bt_crypto* c, struct iovec* iov, size_t n, uint8_t res[16]) {
  (void)c, (void)iov, (void)n, (void)res;
  return false;
}
