#![no_std]
#![forbid(unsafe_code)]

//! Sentry `/dev/tpm0` & `/dev/tpmrm0` 驱动与宿主 `TpmTrade` 服务
//! （`<socketDir>/tpm`，`AF_UNIX` + `SOCK_SEQPACKET`）之间的唯一线协议契约。
//! Go 侧常量与偏移由 `//tools/abi-codegen tpm-go` 在编译期生成。

pub const TPM_CMD_TRANSMIT: u32 = 0x0601;
pub const TPM_CMD_CANCEL: u32 = 0x0602;
pub const TPM_CMD_SNAPSHOT: u32 = 0x0603;
pub const TPM_CMD_RESTORE: u32 = 0x0604;

pub const TPM_RESP_OK: u32 = 0x3600;
pub const TPM_RESP_ERR: u32 = 0x3601;

/// TCG TPM 2.0 命令/响应头固定长度（tag: u16 + size: u32 + cc/rc: u32）。
pub const TPM_FRAME_HEADER_SIZE: usize = 10;

/// 与 libtpms `TPM_BUFFER_MAX` 对齐的最大单帧 TPM 2.0 载荷长度。
pub const TPM_MAX_PAYLOAD_SIZE: usize = 4096;

/// 单条 `SOCK_SEQPACKET` 消息最大长度（线协议头 + 最大 TPM 2.0 帧）。
pub const TPM_MAX_WIRE_SIZE: usize = core::mem::size_of::<TpmReqHeader>() + TPM_MAX_PAYLOAD_SIZE;

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct TpmReqHeader {
    pub opcode: u32,
    pub seq: u32,
    pub payload_len: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct TpmRespHeader {
    pub opcode: u32,
    pub seq: u32,
    pub status: i32,
    pub payload_len: u32,
}

const _: () = assert!(core::mem::size_of::<TpmReqHeader>() == 16);
const _: () = assert!(core::mem::size_of::<TpmRespHeader>() == 16);
const _: () = assert!(core::mem::offset_of!(TpmReqHeader, seq) == 4);
const _: () = assert!(core::mem::offset_of!(TpmRespHeader, seq) == 4);

#[cfg(test)]
mod tests {
    use super::*;
    use zerocopy::{FromBytes, IntoBytes};

    #[test]
    fn wire_headers_round_trip() {
        let req = TpmReqHeader {
            opcode: TPM_CMD_TRANSMIT,
            seq: 42,
            payload_len: 12,
            flags: 0,
        };
        let bytes = req.as_bytes();
        assert_eq!(bytes.len(), 16);
        assert_eq!(TpmReqHeader::read_from_bytes(bytes).unwrap(), req);

        let resp = TpmRespHeader {
            opcode: TPM_RESP_OK,
            seq: 42,
            status: 0,
            payload_len: 10,
        };
        let rbytes = resp.as_bytes();
        assert_eq!(rbytes.len(), 16);
        assert_eq!(TpmRespHeader::read_from_bytes(rbytes).unwrap(), resp);
    }
}
