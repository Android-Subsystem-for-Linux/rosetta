//! Linux Bluetooth Management API (MGMT 1.19) wire tables, encoders, and command dispatcher.

use std::sync::Arc;

use bytes::{BufMut, BytesMut};

use crate::{
    ble_ad::parse_ad_data,
    server::BluetoothServer,
    session::SessionState,
    types::{NativeAdvertisingParams, format_bdaddr, lock_unpoison},
};

macro_rules! define_u16_table {
    ($list:ident; $($name:ident = $val:expr),+ $(,)?) => {
        $(pub const $name: u16 = $val;)+
        pub const $list: &[u16] = &[$($name),+];
    };
}

define_u16_table!(SUPPORTED_MGMT_COMMANDS;
    MGMT_OP_READ_VERSION = 0x0001,
    MGMT_OP_READ_COMMANDS = 0x0002,
    MGMT_OP_READ_INDEX_LIST = 0x0003,
    MGMT_OP_READ_INFO = 0x0004,
    MGMT_OP_SET_POWERED = 0x0005,
    MGMT_OP_SET_DISCOVERABLE = 0x0006,
    MGMT_OP_SET_CONNECTABLE = 0x0007,
    MGMT_OP_SET_FAST_CONNECTABLE = 0x0008,
    MGMT_OP_SET_BONDABLE = 0x0009,
    MGMT_OP_SET_LINK_SECURITY = 0x000A,
    MGMT_OP_SET_SSP = 0x000B,
    MGMT_OP_SET_HS = 0x000C,
    MGMT_OP_SET_LE = 0x000D,
    MGMT_OP_SET_DEV_CLASS = 0x000E,
    MGMT_OP_SET_LOCAL_NAME = 0x000F,
    MGMT_OP_ADD_UUID = 0x0010,
    MGMT_OP_REMOVE_UUID = 0x0011,
    MGMT_OP_LOAD_LINK_KEYS = 0x0012,
    MGMT_OP_LOAD_LONG_TERM_KEYS = 0x0013,
    MGMT_OP_DISCONNECT = 0x0014,
    MGMT_OP_GET_CONNECTIONS = 0x0015,
    MGMT_OP_SET_IO_CAPABILITY = 0x0018,
    MGMT_OP_PAIR_DEVICE = 0x0019,
    MGMT_OP_CANCEL_PAIR_DEVICE = 0x001A,
    MGMT_OP_UNPAIR_DEVICE = 0x001B,
    MGMT_OP_START_DISCOVERY = 0x0023,
    MGMT_OP_STOP_DISCOVERY = 0x0024,
    MGMT_OP_CONFIRM_NAME = 0x0025,
    MGMT_OP_SET_DEVICE_ID = 0x0028,
    MGMT_OP_SET_ADVERTISING = 0x0029,
    MGMT_OP_SET_BREDR = 0x002A,
    MGMT_OP_SET_SCAN_PARAMS = 0x002C,
    MGMT_OP_SET_SECURE_CONN = 0x002D,
    MGMT_OP_SET_PRIVACY = 0x002F,
    MGMT_OP_LOAD_IRKS = 0x0030,
    MGMT_OP_ADD_DEVICE = 0x0033,
    MGMT_OP_REMOVE_DEVICE = 0x0034,
    MGMT_OP_LOAD_CONN_PARAM = 0x0035,
    MGMT_OP_READ_UNCONF_IDX_LIST = 0x0036,
    MGMT_OP_START_SVC_DISCOVERY = 0x003A,
    MGMT_OP_READ_EXT_INDEX_LIST = 0x003C,
    MGMT_OP_READ_ADV_FEATURES = 0x003D,
    MGMT_OP_ADD_ADVERTISING = 0x003E,
    MGMT_OP_REMOVE_ADVERTISING = 0x003F,
    MGMT_OP_GET_ADV_SIZE_INFO = 0x0040,
    MGMT_OP_START_LIM_DISCOVERY = 0x0041,
    MGMT_OP_READ_EXT_INFO = 0x0042,
    MGMT_OP_SET_APPEARANCE = 0x0043,
    MGMT_OP_SET_BLOCKED_KEYS = 0x0046,
    MGMT_OP_READ_EXP_FEATURES = 0x0049,
    MGMT_OP_READ_DEF_SYS_CONFIG = 0x004B,
    MGMT_OP_READ_DEF_RUN_CONFIG = 0x004D,
);

define_u16_table!(SUPPORTED_MGMT_EVENTS;
    MGMT_EV_CMD_COMPLETE = 0x0001,
    MGMT_EV_CMD_STATUS = 0x0002,
    MGMT_EV_NEW_SETTINGS = 0x0006,
    MGMT_EV_CLASS_OF_DEV_CHANGED = 0x0007,
    MGMT_EV_LOCAL_NAME_CHANGED = 0x0008,
    MGMT_EV_DEVICE_CONNECTED = 0x000B,
    MGMT_EV_DEVICE_DISCONNECTED = 0x000C,
    MGMT_EV_DEVICE_FOUND = 0x0012,
    MGMT_EV_DISCOVERING = 0x0013,
    MGMT_EV_DEVICE_UNPAIRED = 0x0016,
    MGMT_EV_ADVERTISING_ADDED = 0x0023,
    MGMT_EV_ADVERTISING_REMOVED = 0x0024,
);

pub const MGMT_VERSION: u8 = 1;
pub const MGMT_REVISION: u16 = 19;
pub const MGMT_HEADER_SIZE: usize = 6;
pub const MGMT_MAX_NAME_LEN: usize = 249;
pub const MGMT_MAX_SHORT_NAME_LEN: usize = 11;
pub const MGMT_ADDR_INFO_SIZE: usize = 7;
pub const HCI_DEV_NONE: u16 = 0xFFFF;
const MGMT_MANUFACTURER_CODE: u16 = 0x00E0;
const MGMT_BT_VERSION_5_2: u8 = 0x0B;
const HCI_BUS_VIRTUAL: u8 = 5;

const MGMT_STATUS_SUCCESS: u8 = 0x00;
const MGMT_STATUS_UNKNOWN_COMMAND: u8 = 0x01;
const MGMT_STATUS_FAILED: u8 = 0x03;
const MGMT_STATUS_REJECTED: u8 = 0x0B;
const MGMT_STATUS_NOT_SUPPORTED: u8 = 0x0C;
const MGMT_STATUS_INVALID_PARAMS: u8 = 0x0D;
const MGMT_STATUS_NOT_POWERED: u8 = 0x0F;
const MGMT_STATUS_INVALID_INDEX: u8 = 0x11;
const MGMT_STATUS_RFKILLED: u8 = 0x12;
const MGMT_STATUS_PERMISSION_DENIED: u8 = 0x14;

pub const MGMT_SETTING_POWERED: u32 = 1 << 0;
pub const MGMT_SETTING_CONNECTABLE: u32 = 1 << 1;
pub const MGMT_SETTING_DISCOVERABLE: u32 = 1 << 3;
pub const MGMT_SETTING_BONDABLE: u32 = 1 << 4;
pub const MGMT_SETTING_SSP: u32 = 1 << 6;
pub const MGMT_SETTING_BREDR: u32 = 1 << 7;
pub const MGMT_SETTING_LE: u32 = 1 << 9;
pub const MGMT_SETTING_ADVERTISING: u32 = 1 << 10;
pub const MGMT_SETTING_SECURE_CONN: u32 = 1 << 11;

pub const MGMT_DEV_FOUND_NOT_CONNECTABLE: u32 = 1 << 2;
pub const MGMT_ADV_FLAG_CONNECTABLE: u32 = 1 << 0;
const MGMT_ADV_SUPPORTED_FLAGS: u32 = 0x7F; // bits 0..6: connectable..local_name
const MGMT_MAX_ADV_INSTANCES: u8 = 4;

pub fn encode_event(event_code: u16, index: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = BytesMut::with_capacity(MGMT_HEADER_SIZE + payload.len());
    out.put_u16_le(event_code);
    out.put_u16_le(index);
    out.put_u16_le(payload.len() as u16);
    out.put_slice(payload);
    out.to_vec()
}

fn encode_complete(opcode: u16, index: u16, data: &[u8]) -> Vec<u8> {
    let mut body = BytesMut::with_capacity(3 + data.len());
    body.put_u16_le(opcode);
    body.put_u8(MGMT_STATUS_SUCCESS);
    body.put_slice(data);
    encode_event(MGMT_EV_CMD_COMPLETE, index, &body)
}

fn encode_status(opcode: u16, index: u16, status: u8) -> Vec<u8> {
    let op = opcode.to_le_bytes();
    encode_event(MGMT_EV_CMD_STATUS, index, &[op[0], op[1], status])
}

pub fn encode_addr(bdaddr: [u8; 6], addr_type: u8) -> [u8; MGMT_ADDR_INFO_SIZE] {
    [
        bdaddr[0], bdaddr[1], bdaddr[2], bdaddr[3], bdaddr[4], bdaddr[5], addr_type,
    ]
}

pub fn encode_device_found(
    bdaddr: [u8; 6],
    addr_type: u8,
    rssi: i8,
    flags: u32,
    eir: &[u8],
) -> Vec<u8> {
    let mut out = BytesMut::with_capacity(MGMT_ADDR_INFO_SIZE + 7 + eir.len());
    out.put_slice(&bdaddr);
    out.put_u8(addr_type);
    out.put_i8(rssi);
    out.put_u32_le(flags);
    out.put_u16_le(eir.len() as u16);
    out.put_slice(eir);
    out.to_vec()
}

pub fn encode_device_connected(bdaddr: [u8; 6], addr_type: u8) -> [u8; MGMT_ADDR_INFO_SIZE + 6] {
    let mut out = [0u8; MGMT_ADDR_INFO_SIZE + 6];
    out[..6].copy_from_slice(&bdaddr);
    out[6] = addr_type;
    out
}

pub fn encode_device_disconnected(bdaddr: [u8; 6], addr_type: u8) -> [u8; MGMT_ADDR_INFO_SIZE + 1] {
    [
        bdaddr[0], bdaddr[1], bdaddr[2], bdaddr[3], bdaddr[4], bdaddr[5], addr_type, 0x03,
    ]
}

pub async fn handle_mgmt_command(
    server: &BluetoothServer,
    session: &Arc<SessionState>,
    raw: &[u8],
) -> Option<Vec<u8>> {
    if raw.len() < MGMT_HEADER_SIZE {
        return None;
    }
    let opcode = u16::from_le_bytes([raw[0], raw[1]]);
    let index = u16::from_le_bytes([raw[2], raw[3]]);
    let plen = usize::from(u16::from_le_bytes([raw[4], raw[5]]));
    if raw.len() < MGMT_HEADER_SIZE + plen {
        return Some(encode_status(opcode, index, MGMT_STATUS_INVALID_PARAMS));
    }
    let params = &raw[MGMT_HEADER_SIZE..MGMT_HEADER_SIZE + plen];

    if let Some(reply) = handle_indexless(opcode, index) {
        return Some(reply);
    }
    if index != 0 {
        return Some(encode_status(opcode, index, MGMT_STATUS_INVALID_INDEX));
    }
    Some(dispatch_controller(server, session, opcode, params).await)
}

fn handle_indexless(opcode: u16, index: u16) -> Option<Vec<u8>> {
    let require_none =
        || (index != HCI_DEV_NONE).then(|| encode_status(opcode, index, MGMT_STATUS_INVALID_INDEX));
    match opcode {
        MGMT_OP_READ_VERSION => Some(require_none().unwrap_or_else(|| {
            let rev = MGMT_REVISION.to_le_bytes();
            encode_complete(opcode, HCI_DEV_NONE, &[MGMT_VERSION, rev[0], rev[1]])
        })),
        MGMT_OP_READ_COMMANDS => Some(require_none().unwrap_or_else(|| {
            let mut out = BytesMut::with_capacity(
                4 + 2 * (SUPPORTED_MGMT_COMMANDS.len() + SUPPORTED_MGMT_EVENTS.len()),
            );
            out.put_u16_le(SUPPORTED_MGMT_COMMANDS.len() as u16);
            out.put_u16_le(SUPPORTED_MGMT_EVENTS.len() as u16);
            for &v in SUPPORTED_MGMT_COMMANDS
                .iter()
                .chain(SUPPORTED_MGMT_EVENTS.iter())
            {
                out.put_u16_le(v);
            }
            encode_complete(opcode, HCI_DEV_NONE, &out)
        })),
        MGMT_OP_READ_INDEX_LIST => Some(
            require_none().unwrap_or_else(|| encode_complete(opcode, HCI_DEV_NONE, &[1, 0, 0, 0])),
        ),
        MGMT_OP_READ_UNCONF_IDX_LIST => Some(encode_complete(opcode, HCI_DEV_NONE, &[0, 0])),
        MGMT_OP_READ_EXT_INDEX_LIST => Some(require_none().unwrap_or_else(|| {
            encode_complete(opcode, HCI_DEV_NONE, &[1, 0, 0, 0, 0x00, HCI_BUS_VIRTUAL])
        })),
        MGMT_OP_READ_EXP_FEATURES => Some(encode_complete(opcode, index, &[0, 0])),
        MGMT_OP_READ_DEF_SYS_CONFIG | MGMT_OP_READ_DEF_RUN_CONFIG => {
            Some(encode_complete(opcode, index, &[]))
        }
        _ => None,
    }
}

async fn dispatch_controller(
    server: &BluetoothServer,
    session: &Arc<SessionState>,
    opcode: u16,
    params: &[u8],
) -> Vec<u8> {
    match opcode {
        MGMT_OP_READ_INFO => read_info(server, session, false),
        MGMT_OP_READ_EXT_INFO => read_info(server, session, true),
        MGMT_OP_SET_POWERED => set_powered(server, session, params),
        MGMT_OP_SET_DISCOVERABLE
        | MGMT_OP_SET_CONNECTABLE
        | MGMT_OP_SET_FAST_CONNECTABLE
        | MGMT_OP_SET_BONDABLE
        | MGMT_OP_SET_LINK_SECURITY
        | MGMT_OP_SET_SSP
        | MGMT_OP_SET_HS
        | MGMT_OP_SET_LE
        | MGMT_OP_SET_BREDR
        | MGMT_OP_SET_SECURE_CONN
        | MGMT_OP_SET_PRIVACY
        | MGMT_OP_SET_ADVERTISING => {
            let cur = SessionState::current_settings_locked(
                &lock_unpoison(&session.inner),
                &server.adapter_info(),
            );
            encode_complete(opcode, 0, &cur.to_le_bytes())
        }
        MGMT_OP_SET_DEV_CLASS => {
            if params.len() < 2 {
                return encode_status(opcode, 0, MGMT_STATUS_INVALID_PARAMS);
            }
            let dc = [params[1], params[0], 0];
            lock_unpoison(&session.inner).dev_class = dc;
            encode_complete(opcode, 0, &dc)
        }
        MGMT_OP_SET_LOCAL_NAME => set_local_name(session, params),
        MGMT_OP_ADD_UUID | MGMT_OP_REMOVE_UUID => {
            let Ok(u) = <[u8; 16]>::try_from(params.get(..16).unwrap_or_default()) else {
                return encode_status(opcode, 0, MGMT_STATUS_INVALID_PARAMS);
            };
            let mut st = lock_unpoison(&session.inner);
            if opcode == MGMT_OP_ADD_UUID {
                st.uuids.insert(u, params.get(16).copied().unwrap_or(0));
            } else {
                st.uuids.remove(&u);
            }
            encode_complete(opcode, 0, &st.dev_class)
        }
        MGMT_OP_SET_APPEARANCE => {
            if params.len() < 2 {
                return encode_status(opcode, 0, MGMT_STATUS_INVALID_PARAMS);
            }
            lock_unpoison(&session.inner).appearance = u16::from_le_bytes([params[0], params[1]]);
            encode_complete(opcode, 0, &[])
        }
        MGMT_OP_LOAD_LINK_KEYS
        | MGMT_OP_LOAD_LONG_TERM_KEYS
        | MGMT_OP_LOAD_IRKS
        | MGMT_OP_LOAD_CONN_PARAM
        | MGMT_OP_SET_IO_CAPABILITY
        | MGMT_OP_SET_DEVICE_ID
        | MGMT_OP_SET_SCAN_PARAMS
        | MGMT_OP_SET_BLOCKED_KEYS => encode_complete(opcode, 0, &[]),
        MGMT_OP_ADD_DEVICE
        | MGMT_OP_REMOVE_DEVICE
        | MGMT_OP_CONFIRM_NAME
        | MGMT_OP_CANCEL_PAIR_DEVICE => {
            if params.len() < MGMT_ADDR_INFO_SIZE {
                encode_status(opcode, 0, MGMT_STATUS_INVALID_PARAMS)
            } else {
                encode_complete(opcode, 0, &params[..MGMT_ADDR_INFO_SIZE])
            }
        }
        MGMT_OP_GET_CONNECTIONS => get_connections(session),
        MGMT_OP_DISCONNECT => disconnect(session, params),
        MGMT_OP_PAIR_DEVICE => pair_device(server, session, params).await,
        MGMT_OP_UNPAIR_DEVICE => encode_status(opcode, 0, MGMT_STATUS_NOT_SUPPORTED),
        MGMT_OP_START_DISCOVERY | MGMT_OP_START_SVC_DISCOVERY | MGMT_OP_START_LIM_DISCOVERY => {
            set_discovery(server, session, opcode, true, params).await
        }
        MGMT_OP_STOP_DISCOVERY => set_discovery(server, session, opcode, false, params).await,
        MGMT_OP_READ_ADV_FEATURES => read_adv_features(session),
        MGMT_OP_GET_ADV_SIZE_INFO => {
            if params.len() < 5 {
                encode_status(opcode, 0, MGMT_STATUS_INVALID_PARAMS)
            } else {
                let mut out = [0u8; 7];
                out[..5].copy_from_slice(&params[..5]);
                out[5..7].copy_from_slice(&[31, 31]);
                encode_complete(opcode, 0, &out)
            }
        }
        MGMT_OP_ADD_ADVERTISING => add_advertising(server, session, params).await,
        MGMT_OP_REMOVE_ADVERTISING => remove_advertising(server, session, params).await,
        _ => encode_status(opcode, 0, MGMT_STATUS_UNKNOWN_COMMAND),
    }
}

fn read_info(server: &BluetoothServer, session: &SessionState, ext: bool) -> Vec<u8> {
    let adapter = server.adapter_info();
    let addr = server.controller_bdaddr();
    let (supported, current, dev_class, name, short_name) = {
        let st = lock_unpoison(&session.inner);
        (
            SessionState::supported_settings(&adapter),
            SessionState::current_settings_locked(&st, &adapter),
            st.dev_class,
            st.local_name.clone(),
            st.local_short_name.clone(),
        )
    };
    let mut out = BytesMut::with_capacity(280);
    out.put_slice(&addr);
    out.put_u8(MGMT_BT_VERSION_5_2);
    out.put_u16_le(MGMT_MANUFACTURER_CODE);
    out.put_u32_le(supported);
    out.put_u32_le(current);
    if !ext {
        out.put_slice(&dev_class);
        put_fixed_c_str(&mut out, &name, MGMT_MAX_NAME_LEN);
        put_fixed_c_str(&mut out, &short_name, MGMT_MAX_SHORT_NAME_LEN);
        return encode_complete(MGMT_OP_READ_INFO, 0, &out);
    }
    let bytes = &name.as_bytes()[..name.len().min(240)];
    if bytes.is_empty() {
        out.put_u16_le(0);
    } else {
        out.put_u16_le((bytes.len() + 2) as u16);
        out.put_u8((bytes.len() + 1) as u8);
        out.put_u8(0x09); // Complete Local Name AD type
        out.put_slice(bytes);
    }
    encode_complete(MGMT_OP_READ_EXT_INFO, 0, &out)
}

fn set_powered(server: &BluetoothServer, session: &SessionState, params: &[u8]) -> Vec<u8> {
    let Some(&want) = params.first() else {
        return encode_status(MGMT_OP_SET_POWERED, 0, MGMT_STATUS_INVALID_PARAMS);
    };
    let adapter = server.adapter_info();
    let current = SessionState::current_settings_locked(&lock_unpoison(&session.inner), &adapter);
    let host_on = adapter.powered && adapter.permission_granted;
    if want != 0 && !host_on {
        let code = if !adapter.permission_granted {
            MGMT_STATUS_PERMISSION_DENIED
        } else {
            MGMT_STATUS_RFKILLED
        };
        return encode_status(MGMT_OP_SET_POWERED, 0, code);
    }
    if want == 0 && host_on {
        return encode_status(MGMT_OP_SET_POWERED, 0, MGMT_STATUS_REJECTED);
    }
    encode_complete(MGMT_OP_SET_POWERED, 0, &current.to_le_bytes())
}

fn set_local_name(session: &SessionState, params: &[u8]) -> Vec<u8> {
    let need = MGMT_MAX_NAME_LEN + MGMT_MAX_SHORT_NAME_LEN;
    if params.len() < need {
        return encode_status(MGMT_OP_SET_LOCAL_NAME, 0, MGMT_STATUS_INVALID_PARAMS);
    }
    let name = trim_c_str(&params[..MGMT_MAX_NAME_LEN]);
    let short_name = trim_c_str(&params[MGMT_MAX_NAME_LEN..need]);
    let mut st = lock_unpoison(&session.inner);
    if !name.is_empty() {
        st.local_name = name;
    }
    if !short_name.is_empty() {
        st.local_short_name = short_name;
    }
    encode_complete(MGMT_OP_SET_LOCAL_NAME, 0, &params[..need])
}

fn get_connections(session: &SessionState) -> Vec<u8> {
    let conns = session.active_conns_snapshot();
    let mut out = BytesMut::with_capacity(2 + MGMT_ADDR_INFO_SIZE * conns.len());
    out.put_u16_le(conns.len() as u16);
    for c in conns {
        out.put_slice(&c.bdaddr);
        out.put_u8(c.addr_type);
    }
    encode_complete(MGMT_OP_GET_CONNECTIONS, 0, &out)
}

fn disconnect(session: &SessionState, params: &[u8]) -> Vec<u8> {
    if params.len() < MGMT_ADDR_INFO_SIZE {
        return encode_status(MGMT_OP_DISCONNECT, 0, MGMT_STATUS_INVALID_PARAMS);
    }
    let bd: [u8; 6] = params[..6].try_into().unwrap_or_default();
    let addr = format_bdaddr(bd);
    let mut to_close = Vec::new();
    lock_unpoison(&session.inner).gatt_servers.retain(|_, g| {
        let matched = g.peer_addr().eq_ignore_ascii_case(&addr);
        if matched {
            to_close.push(Arc::clone(g));
        }
        !matched
    });
    for g in to_close {
        g.close(true);
    }
    encode_complete(MGMT_OP_DISCONNECT, 0, &params[..MGMT_ADDR_INFO_SIZE])
}

async fn pair_device(server: &BluetoothServer, session: &SessionState, params: &[u8]) -> Vec<u8> {
    if params.len() < MGMT_ADDR_INFO_SIZE {
        return encode_status(MGMT_OP_PAIR_DEVICE, 0, MGMT_STATUS_INVALID_PARAMS);
    }
    let bd: [u8; 6] = params[..6].try_into().unwrap_or_default();
    match server
        .host()
        .create_bond(session.id.clone(), format_bdaddr(bd), params[6])
        .await
    {
        Ok(()) => encode_complete(MGMT_OP_PAIR_DEVICE, 0, &params[..MGMT_ADDR_INFO_SIZE]),
        Err(_) => encode_status(MGMT_OP_PAIR_DEVICE, 0, MGMT_STATUS_FAILED),
    }
}

async fn set_discovery(
    server: &BluetoothServer,
    session: &SessionState,
    opcode: u16,
    enabled: bool,
    params: &[u8],
) -> Vec<u8> {
    let Some(&mask) = params.first() else {
        return encode_status(opcode, 0, MGMT_STATUS_INVALID_PARAMS);
    };
    let res = server
        .host()
        .set_discovery(session.id.clone(), enabled, u32::from(mask))
        .await;
    if enabled && res.is_err() {
        return encode_status(opcode, 0, MGMT_STATUS_NOT_POWERED);
    }
    let mut st = lock_unpoison(&session.inner);
    st.discovering = enabled;
    if enabled {
        st.discovery_mask = mask;
    }
    drop(st);
    session.broadcast_mgmt_critical(MGMT_EV_DISCOVERING, &[mask, u8::from(enabled)]);
    encode_complete(opcode, 0, &[mask])
}

fn read_adv_features(session: &SessionState) -> Vec<u8> {
    let instances: Vec<u8> = lock_unpoison(&session.inner)
        .adv_instances
        .iter()
        .copied()
        .collect();
    let mut out = BytesMut::with_capacity(8 + instances.len());
    out.put_u32_le(MGMT_ADV_SUPPORTED_FLAGS);
    out.put_slice(&[31, 31, MGMT_MAX_ADV_INSTANCES, instances.len() as u8]);
    out.put_slice(&instances);
    encode_complete(MGMT_OP_READ_ADV_FEATURES, 0, &out)
}

async fn add_advertising(
    server: &BluetoothServer,
    session: &Arc<SessionState>,
    params: &[u8],
) -> Vec<u8> {
    if params.len() < 11 {
        return encode_status(MGMT_OP_ADD_ADVERTISING, 0, MGMT_STATUS_INVALID_PARAMS);
    }
    let instance = params[0];
    let flags = u32::from_le_bytes([params[1], params[2], params[3], params[4]]);
    let timeout = u16::from_le_bytes([params[7], params[8]]);
    let adv_len = usize::from(params[9]);
    let scan_rsp_len = usize::from(params[10]);
    if instance == 0
        || instance > MGMT_MAX_ADV_INSTANCES
        || params.len() < 11 + adv_len + scan_rsp_len
    {
        return encode_status(MGMT_OP_ADD_ADVERTISING, 0, MGMT_STATUS_INVALID_PARAMS);
    }
    server.trigger_local_gatt_probe(session);
    let connectable = flags & MGMT_ADV_FLAG_CONNECTABLE != 0;
    let req = NativeAdvertisingParams {
        instance: u32::from(instance),
        enabled: true,
        connectable,
        scannable: scan_rsp_len > 0 || connectable,
        adv_data: parse_ad_data(&params[11..11 + adv_len]),
        scan_rsp_data: parse_ad_data(&params[11 + adv_len..11 + adv_len + scan_rsp_len]),
        timeout_seconds: u32::from(timeout),
    };
    let res = server.host().set_advertising(session.id.clone(), req).await;
    if res.is_err() {
        return encode_status(MGMT_OP_ADD_ADVERTISING, 0, MGMT_STATUS_FAILED);
    }
    finish_advertising(server, session, instance, true)
}

async fn remove_advertising(
    server: &BluetoothServer,
    session: &SessionState,
    params: &[u8],
) -> Vec<u8> {
    let Some(&instance) = params.first() else {
        return encode_status(MGMT_OP_REMOVE_ADVERTISING, 0, MGMT_STATUS_INVALID_PARAMS);
    };
    let req = NativeAdvertisingParams {
        instance: u32::from(instance),
        ..NativeAdvertisingParams::default()
    };
    let _ = server.host().set_advertising(session.id.clone(), req).await;
    finish_advertising(server, session, instance, false)
}

fn finish_advertising(
    server: &BluetoothServer,
    session: &SessionState,
    instance: u8,
    added: bool,
) -> Vec<u8> {
    let settings = {
        let mut st = lock_unpoison(&session.inner);
        if added {
            st.adv_instances.insert(instance);
        } else if instance == 0 {
            st.adv_instances.clear();
        } else {
            st.adv_instances.remove(&instance);
        }
        SessionState::current_settings_locked(&st, &server.adapter_info())
    };
    let (ev, op) = if added {
        (MGMT_EV_ADVERTISING_ADDED, MGMT_OP_ADD_ADVERTISING)
    } else {
        (MGMT_EV_ADVERTISING_REMOVED, MGMT_OP_REMOVE_ADVERTISING)
    };
    session.broadcast_mgmt_critical(ev, &[instance]);
    session.broadcast_mgmt_critical(MGMT_EV_NEW_SETTINGS, &settings.to_le_bytes());
    encode_complete(op, 0, &[instance])
}

fn put_fixed_c_str(dst: &mut BytesMut, s: &str, width: usize) {
    let bytes = s.as_bytes();
    let copy_len = bytes.len().min(width.saturating_sub(1));
    dst.put_slice(&bytes[..copy_len]);
    dst.put_bytes(0, width - copy_len);
}

fn trim_c_str(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).trim().to_owned()
}
