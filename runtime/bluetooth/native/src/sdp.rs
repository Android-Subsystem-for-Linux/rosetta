//! Minimal read-only Bluetooth SDP PDU responder (Core Spec Vol 3, Part B) synthesizing
//! service records from Android `BluetoothDevice.getUuids()` on L2CAP PSM 1.

use std::collections::HashMap;

use bytes::{BufMut, BytesMut};
use uuid::Uuid;

const SDP_ERR_RSP: u8 = 0x01;
const SDP_SVC_SEARCH_REQ: u8 = 0x02;
const SDP_SVC_SEARCH_RSP: u8 = 0x03;
const SDP_SVC_ATTR_REQ: u8 = 0x04;
const SDP_SVC_ATTR_RSP: u8 = 0x05;
const SDP_SVC_SEARCH_ATTR_REQ: u8 = 0x06;
const SDP_SVC_SEARCH_ATTR_RSP: u8 = 0x07;

const ERR_INVALID_SYNTAX: u16 = 0x0003;
const ERR_INVALID_PDU: u16 = 0x0004;
const ERR_INVALID_CONT: u16 = 0x0005;

const ATTR_RECORD_HANDLE: u16 = 0x0000;
const ATTR_SERVICE_CLASS_LIST: u16 = 0x0001;
const ATTR_PROTOCOL_DESC_LIST: u16 = 0x0004;
const ATTR_BROWSE_GROUP_LIST: u16 = 0x0005;

const UUID_L2CAP: u16 = 0x0100;
const UUID_RFCOMM: u16 = 0x0003;
const UUID_PUBLIC_BROWSE: u16 = 0x1002;
const BASE_TAIL: [u8; 12] = [
    0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0x80, 0x5F, 0x9B, 0x34, 0xFB,
];

#[derive(Clone, Debug)]
pub struct SdpBinding {
    pub uuid: String,
    pub channel: u8,
}

struct SdpRecord {
    handle: u32,
    uuid: String,
    encoded: Vec<u8>,
}

pub struct SdpResponder {
    records: Vec<SdpRecord>,
    cont: HashMap<u16, Vec<u8>>,
}

impl SdpResponder {
    pub fn new(bindings: &[SdpBinding]) -> Self {
        let records = bindings
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let handle = 0x10001 + i as u32;
                SdpRecord {
                    handle,
                    uuid: b.uuid.to_ascii_lowercase(),
                    encoded: build_record_bytes(handle, &b.uuid, b.channel),
                }
            })
            .collect();
        Self {
            records,
            cont: HashMap::new(),
        }
    }

    pub fn handle_pdu(&mut self, pdu: &[u8]) -> Vec<u8> {
        if pdu.len() < 5 {
            return encode_error(0, ERR_INVALID_PDU);
        }
        let op = pdu[0];
        let txn = u16::from_be_bytes([pdu[1], pdu[2]]);
        let plen = usize::from(u16::from_be_bytes([pdu[3], pdu[4]]));
        if pdu.len() < 5 + plen {
            return encode_error(txn, ERR_INVALID_PDU);
        }
        let params = &pdu[5..5 + plen];
        match op {
            SDP_SVC_SEARCH_REQ => self.handle_search(txn, params),
            SDP_SVC_ATTR_REQ => self.handle_attr(txn, params),
            SDP_SVC_SEARCH_ATTR_REQ => self.handle_search_attr(txn, params),
            _ => encode_error(txn, ERR_INVALID_SYNTAX),
        }
    }

    fn handle_search(&self, txn: u16, params: &[u8]) -> Vec<u8> {
        let Some((uuids, next)) = parse_seq_uuids(params) else {
            return encode_error(txn, ERR_INVALID_SYNTAX);
        };
        if next + 3 > params.len() {
            return encode_error(txn, ERR_INVALID_SYNTAX);
        }
        let max_cnt = usize::from(u16::from_be_bytes([params[next], params[next + 1]]));
        let mut handles: Vec<u32> = self
            .records
            .iter()
            .filter(|r| record_matches(r, &uuids))
            .map(|r| r.handle)
            .collect();
        if max_cnt < handles.len() {
            handles.truncate(max_cnt);
        }
        let mut body = BytesMut::with_capacity(5 + handles.len() * 4);
        body.put_u16(handles.len() as u16);
        body.put_u16(handles.len() as u16);
        for h in handles {
            body.put_u32(h);
        }
        body.put_u8(0); // continuation len
        encode_pdu(SDP_SVC_SEARCH_RSP, txn, &body)
    }

    fn handle_attr(&mut self, txn: u16, params: &[u8]) -> Vec<u8> {
        if params.len() < 7 {
            return encode_error(txn, ERR_INVALID_SYNTAX);
        }
        let handle = u32::from_be_bytes([params[0], params[1], params[2], params[3]]);
        let max_bytes = usize::from(u16::from_be_bytes([params[4], params[5]])).max(7);
        let Some(after_attrs) = skip_element(&params[6..]) else {
            return encode_error(txn, ERR_INVALID_SYNTAX);
        };
        let cont = &params[6 + after_attrs..];
        let full = self
            .records
            .iter()
            .find(|r| r.handle == handle)
            .map_or_else(|| encode_seq(&[]), |r| r.encoded.clone());
        self.reply_chunked(SDP_SVC_ATTR_RSP, txn, max_bytes, cont, full)
    }

    fn handle_search_attr(&mut self, txn: u16, params: &[u8]) -> Vec<u8> {
        let Some((uuids, next)) = parse_seq_uuids(params) else {
            return encode_error(txn, ERR_INVALID_SYNTAX);
        };
        if next + 3 > params.len() {
            return encode_error(txn, ERR_INVALID_SYNTAX);
        }
        let max_bytes = usize::from(u16::from_be_bytes([params[next], params[next + 1]])).max(7);
        let Some(after_attrs) = skip_element(&params[next + 2..]) else {
            return encode_error(txn, ERR_INVALID_SYNTAX);
        };
        let cont = &params[next + 2 + after_attrs..];
        let mut inner = Vec::new();
        for rec in &self.records {
            if record_matches(rec, &uuids) {
                inner.extend_from_slice(&rec.encoded);
            }
        }
        self.reply_chunked(
            SDP_SVC_SEARCH_ATTR_RSP,
            txn,
            max_bytes,
            cont,
            encode_seq(&inner),
        )
    }

    fn reply_chunked(
        &mut self,
        op: u8,
        txn: u16,
        max_bytes: usize,
        cont: &[u8],
        fresh: Vec<u8>,
    ) -> Vec<u8> {
        if cont.is_empty() {
            return encode_error(txn, ERR_INVALID_SYNTAX);
        }
        let clen = usize::from(cont[0]);
        if cont.len() < 1 + clen {
            return encode_error(txn, ERR_INVALID_CONT);
        }
        let (buf, offset, token) = if clen == 0 {
            (fresh, 0usize, txn)
        } else if clen == 4 {
            let tok = u16::from_be_bytes([cont[1], cont[2]]);
            let off = usize::from(u16::from_be_bytes([cont[3], cont[4]]));
            let Some(saved) = self.cont.remove(&tok) else {
                return encode_error(txn, ERR_INVALID_CONT);
            };
            if off > saved.len() {
                return encode_error(txn, ERR_INVALID_CONT);
            }
            (saved, off, tok)
        } else {
            return encode_error(txn, ERR_INVALID_CONT);
        };

        let end = (offset + max_bytes).min(buf.len());
        let chunk = &buf[offset..end];
        let mut body = BytesMut::with_capacity(2 + chunk.len() + 5);
        body.put_u16(chunk.len() as u16);
        body.put_slice(chunk);
        if end < buf.len() {
            body.put_u8(4);
            body.put_u16(token);
            body.put_u16(end as u16);
            self.cont.insert(token, buf);
        } else {
            body.put_u8(0);
        }
        encode_pdu(op, txn, &body)
    }
}

fn encode_pdu(op: u8, txn: u16, body: &[u8]) -> Vec<u8> {
    let mut out = BytesMut::with_capacity(5 + body.len());
    out.put_u8(op);
    out.put_u16(txn);
    out.put_u16(body.len() as u16);
    out.put_slice(body);
    out.to_vec()
}

fn encode_error(txn: u16, code: u16) -> Vec<u8> {
    encode_pdu(SDP_ERR_RSP, txn, &code.to_be_bytes())
}

fn encode_seq(inner: &[u8]) -> Vec<u8> {
    let mut out = BytesMut::with_capacity(3 + inner.len());
    if inner.len() <= 0xFF {
        out.put_u8(0x35);
        out.put_u8(inner.len() as u8);
    } else {
        out.put_u8(0x36);
        out.put_u16(inner.len() as u16);
    }
    out.put_slice(inner);
    out.to_vec()
}

fn encode_u16_attr(id: u16, value: &[u8], dst: &mut Vec<u8>) {
    dst.push(0x09); // uint16
    dst.extend_from_slice(&id.to_be_bytes());
    dst.extend_from_slice(value);
}

fn encode_uuid_elem(raw: &str) -> Vec<u8> {
    if let Ok(u) = Uuid::parse_str(raw.trim()) {
        let b = u.as_bytes();
        if b[0] == 0 && b[1] == 0 && b[4..] == BASE_TAIL {
            return vec![0x19, b[2], b[3]];
        }
        let mut out = Vec::with_capacity(17);
        out.push(0x1C);
        out.extend_from_slice(b);
        return out;
    }
    vec![0x19, 0x11, 0x01]
}

fn build_record_bytes(handle: u32, uuid: &str, channel: u8) -> Vec<u8> {
    let mut body = Vec::new();
    let mut h_val = vec![0x0A];
    h_val.extend_from_slice(&handle.to_be_bytes());
    encode_u16_attr(ATTR_RECORD_HANDLE, &h_val, &mut body);

    let cls = encode_seq(&encode_uuid_elem(uuid));
    encode_u16_attr(ATTR_SERVICE_CLASS_LIST, &cls, &mut body);

    let l2cap_entry = encode_seq(&[0x19, (UUID_L2CAP >> 8) as u8, UUID_L2CAP as u8]);
    let rfcomm_entry = encode_seq(&[
        0x19,
        (UUID_RFCOMM >> 8) as u8,
        UUID_RFCOMM as u8,
        0x08,
        channel,
    ]);
    let mut protos = l2cap_entry;
    protos.extend_from_slice(&rfcomm_entry);
    encode_u16_attr(ATTR_PROTOCOL_DESC_LIST, &encode_seq(&protos), &mut body);

    let browse = encode_seq(&[
        0x19,
        (UUID_PUBLIC_BROWSE >> 8) as u8,
        UUID_PUBLIC_BROWSE as u8,
    ]);
    encode_u16_attr(ATTR_BROWSE_GROUP_LIST, &browse, &mut body);
    encode_seq(&body)
}

fn element_bounds(data: &[u8]) -> Option<(u8, usize, usize)> {
    let header = *data.first()?;
    let typ = header >> 3;
    let size_idx = header & 0x07;
    let (hdr_len, val_len) = match size_idx {
        0 => (1, if typ == 0 { 0 } else { 1 }),
        1 => (1, 2),
        2 => (1, 4),
        3 => (1, 8),
        4 => (1, 16),
        5 => (2, usize::from(*data.get(1)?)),
        6 => (
            3,
            usize::from(u16::from_be_bytes([*data.get(1)?, *data.get(2)?])),
        ),
        _ => return None,
    };
    if hdr_len + val_len > data.len() {
        return None;
    }
    Some((typ, hdr_len, hdr_len + val_len))
}

fn skip_element(data: &[u8]) -> Option<usize> {
    element_bounds(data).map(|(_, _, end)| end)
}

fn parse_seq_uuids(data: &[u8]) -> Option<(Vec<String>, usize)> {
    let (typ, start, end) = element_bounds(data)?;
    if typ != 6 {
        return None;
    }
    let mut cur = &data[start..end];
    let mut out = Vec::new();
    while !cur.is_empty() {
        let (et, vs, ve) = element_bounds(cur)?;
        if et == 3 {
            let v = &cur[vs..ve];
            let s = match v.len() {
                2 => format!(
                    "0000{:04x}-0000-1000-8000-00805f9b34fb",
                    u16::from_be_bytes([v[0], v[1]])
                ),
                4 => format!(
                    "{:08x}-0000-1000-8000-00805f9b34fb",
                    u32::from_be_bytes([v[0], v[1], v[2], v[3]])
                ),
                16 => Uuid::from_slice(v).ok()?.hyphenated().to_string(),
                _ => String::new(),
            };
            if !s.is_empty() {
                out.push(s);
            }
        }
        cur = &cur[ve..];
    }
    Some((out, end))
}

fn record_matches(rec: &SdpRecord, query: &[String]) -> bool {
    if query.is_empty() {
        return true;
    }
    query.iter().any(|u| {
        u == &rec.uuid
            || u == "00001002-0000-1000-8000-00805f9b34fb"
            || u == "00000100-0000-1000-8000-00805f9b34fb"
            || u == "00000003-0000-1000-8000-00805f9b34fb"
    })
}
