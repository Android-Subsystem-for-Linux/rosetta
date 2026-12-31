// Minimal freestanding ntdll.dll / wow64.dll import signatures for bindgen.
// Uses built-in 64-bit Windows LLP64 scalar types so zero sysroot headers are needed.
#pragma once

typedef int NTSTATUS;
typedef unsigned int ULONG;
typedef unsigned short USHORT;
typedef unsigned char BOOLEAN;
typedef void* HANDLE;
typedef unsigned long long ULONG_PTR;
typedef unsigned long long SIZE_T;

typedef NTSTATUS (*WINE_UNIX_CALL_DISPATCHER)(unsigned long long handle, unsigned int code,
                                              void* args);

// ntdll.dll
// Under ARM64EC COFF, `__imp_KiUserExceptionDispatcher` resolves to AuxiliaryIAT (the native
// ARM64 entry), avoiding the x64 import thunk emitted for `&KiUserExceptionDispatcher`.
extern void* __imp_KiUserExceptionDispatcher;
extern NTSTATUS NtAllocateVirtualMemory(HANDLE process, void** base_address, ULONG_PTR zero_bits,
                                        SIZE_T* region_size, ULONG allocation_type, ULONG protect);
extern NTSTATUS NtContinue(const void* context, BOOLEAN alertable);
extern NTSTATUS NtFreeVirtualMemory(HANDLE process, void** base_address, SIZE_T* region_size,
                                    ULONG free_type);
extern NTSTATUS NtProtectVirtualMemory(HANDLE process, void** base_address, SIZE_T* region_size,
                                       ULONG new_protect, ULONG* old_protect);
extern NTSTATUS NtQueryInformationThread(HANDLE thread, ULONG info_class, void* info,
                                         ULONG info_len, ULONG* return_len);
extern NTSTATUS NtQuerySystemInformation(ULONG info_class, void* info, ULONG info_len,
                                         ULONG* return_len);
extern NTSTATUS NtRaiseException(const void* exception_record, const void* context,
                                 BOOLEAN first_chance);
extern NTSTATUS NtReadVirtualMemory(HANDLE process, const void* base_address, void* buffer,
                                    SIZE_T buffer_size, SIZE_T* number_of_bytes_read);
extern NTSTATUS NtResumeThread(HANDLE thread, ULONG* previous_suspend_count);
extern NTSTATUS NtSetInformationThread(HANDLE thread, ULONG info_class, const void* info,
                                       ULONG info_len);
extern NTSTATUS NtSuspendThread(HANDLE thread, ULONG* previous_suspend_count);
extern NTSTATUS NtWriteVirtualMemory(HANDLE process, void* base_address, const void* buffer,
                                     SIZE_T buffer_size, SIZE_T* number_of_bytes_written);
extern void RtlCaptureContext(void* context);
extern void RtlRaiseException(const void* exception_record);
extern WINE_UNIX_CALL_DISPATCHER* __imp___wine_unix_call_dispatcher;

// wow64.dll
extern NTSTATUS Wow64SystemServiceEx(ULONG number, ULONG* args);
extern NTSTATUS Wow64RaiseException(int code, void* exception_record);
