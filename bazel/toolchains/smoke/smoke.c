#include <stdint.h>

int smoke_add(int a, int b) {
  return a + b;
}

int main(void) {
  return smoke_add(2, 3) == 5 ? 0 : 1;
}
