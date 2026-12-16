#include <cstdint>

extern "C" int smoke_cxx(int x) {
  return x + 1;
}

int main() {
  return smoke_cxx(41) == 42 ? 0 : 1;
}
