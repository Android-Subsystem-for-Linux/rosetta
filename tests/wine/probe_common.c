#include "probe_common.h"

#define WS_OVERLAPPEDWINDOW 0x00CF0000u

// MSVC-target freestanding binaries using floats reference _fltused.
int _fltused = 0;

// Freestanding compilers may emit calls to memset/memcpy for struct initialization.
void* memset(void* dst, int value, SIZE_T count) {
  BYTE* p = (BYTE*)dst;
  for (SIZE_T i = 0; i < count; ++i) {
    p[i] = (BYTE)value;
  }
  return dst;
}

void* memcpy(void* dst, const void* src, SIZE_T count) {
  BYTE* d = (BYTE*)dst;
  const BYTE* s = (const BYTE*)src;
  for (SIZE_T i = 0; i < count; ++i) {
    d[i] = s[i];
  }
  return dst;
}

DWORD str_len(const char* s) {
  DWORD n = 0;
  while (s[n] != '\0') {
    ++n;
  }
  return n;
}

BOOL str_eq(const char* a, const char* b) {
  DWORD i = 0;
  while (a[i] != '\0' && b[i] != '\0') {
    if (a[i] != b[i]) {
      return 0;
    }
    ++i;
  }
  return a[i] == b[i];
}

void write_raw(const char* s, DWORD len) {
  DWORD written = 0;
  WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), s, len, &written, 0);
}

void write_str(const char* s) {
  write_raw(s, str_len(s));
}

void write_u32(DWORD v) {
  char buf[16];
  int i = 0;
  if (v == 0) {
    write_raw("0", 1);
    return;
  }
  while (v > 0) {
    buf[i++] = (char)('0' + (v % 10u));
    v /= 10u;
  }
  char out[16];
  for (int j = 0; j < i; ++j) {
    out[j] = buf[i - 1 - j];
  }
  write_raw(out, (DWORD)i);
}

void write_hex32(DWORD v) {
  static const char hex[] = "0123456789abcdef";
  char out[12];
  out[0] = '"';
  out[1] = '0';
  out[2] = 'x';
  for (int i = 0; i < 8; ++i) {
    out[3 + i] = hex[(v >> ((7 - i) * 4)) & 0xfu];
  }
  out[11] = '"';
  write_raw(out, 12);
}

void write_json_str(const char* s) {
  write_raw("\"", 1);
  if (s) {
    for (DWORD i = 0; s[i] != '\0'; ++i) {
      unsigned char c = (unsigned char)s[i];
      if (c == '"' || c == '\\') {
        char esc[2] = {'\\', (char)c};
        write_raw(esc, 2);
      } else if (c >= 0x20 && c < 0x7f) {
        char ch = (char)c;
        write_raw(&ch, 1);
      } else {
        write_raw("?", 1);
      }
    }
  }
  write_raw("\"", 1);
}

void write_json_wstr_ascii(const WCHAR* s, DWORD max_len) {
  write_raw("\"", 1);
  if (s) {
    for (DWORD i = 0; i < max_len && s[i] != 0; ++i) {
      WCHAR c = s[i];
      if (c == '"' || c == '\\') {
        char esc[2] = {'\\', (char)c};
        write_raw(esc, 2);
      } else if (c >= 0x20 && c < 0x7f) {
        char ch = (char)c;
        write_raw(&ch, 1);
      } else {
        write_raw("?", 1);
      }
    }
  }
  write_raw("\"", 1);
}

BOOL env_eq(const char* name, const char* expected) {
  char buf[32];
  DWORD n = GetEnvironmentVariableA(name, buf, (DWORD)sizeof(buf));
  if (n == 0 || n >= sizeof(buf)) {
    return 0;
  }
  buf[n] = '\0';
  return str_eq(buf, expected);
}

int env_dxvk_expect(void) {
  char buf[16];
  DWORD n = GetEnvironmentVariableA("ASL_PROBE_EXPECT_DXVK", buf, (DWORD)sizeof(buf));
  if (n == 0 || n >= sizeof(buf)) {
    return 0;
  }
  buf[n] = '\0';
  if (str_eq(buf, "3")) {
    return 3;
  }
  if (str_eq(buf, "2")) {
    return 2;
  }
  if (str_eq(buf, "1")) {
    return 1;
  }
  return 0;
}

void emit_prefix(const char* check) {
  write_str("{\"check\":");
  write_json_str(check);
  write_str(",\"arch\":\"" PROBE_ARCH "\",\"status\":");
}

typedef HWND(WINAPI* pfn_CreateWindowExA)(DWORD, LPCSTR, LPCSTR, DWORD, int, int, int, int, HWND,
                                          HANDLE, HINSTANCE, LPVOID);

HWND create_hidden_window(HMODULE* out_user32, pfn_DestroyWindow* out_destroy) {
  HMODULE u32 = LoadLibraryA("user32.dll");
  *out_user32 = u32;
  *out_destroy = 0;
  if (!u32) {
    return 0;
  }
  pfn_CreateWindowExA create_wnd = (pfn_CreateWindowExA)GetProcAddress(u32, "CreateWindowExA");
  *out_destroy = (pfn_DestroyWindow)GetProcAddress(u32, "DestroyWindow");
  if (!create_wnd) {
    return 0;
  }
  return create_wnd(0, "STATIC", "asl-wine-probe", WS_OVERLAPPEDWINDOW, 0, 0, 64, 64, 0, 0, 0, 0);
}
