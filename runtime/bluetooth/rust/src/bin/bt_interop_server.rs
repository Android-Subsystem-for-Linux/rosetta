//! Standalone host test server for Go `godbus` <-> Rust `zbus` P2P interop tests.

use std::{
    io::{BufRead, Write},
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use asl_bluetooth::{
    server::BluetoothServer,
    types::{
        ADDR_TYPE_LE_PUBLIC, BluetoothError, BluetoothHost, NativeAdapterInfo,
        NativeAdvertisingParams, NativeGattCharacteristic, NativeGattDatabase,
        NativeGattReadResult, NativeGattService, NativeGattSessionInfo, NativeStreamHandle,
        NativeStreamReady, SPP_UUID,
    },
};

struct InteropHost {
    server: OnceLock<Arc<BluetoothServer>>,
}

#[async_trait::async_trait]
impl BluetoothHost for InteropHost {
    fn on_active_sessions_changed(&self, _count: u32) {}
    async fn set_discovery(&self, _s: String, _e: bool, _m: u32) -> Result<(), BluetoothError> {
        Ok(())
    }
    async fn create_bond(&self, _s: String, _a: String, _t: u8) -> Result<(), BluetoothError> {
        Ok(())
    }
    async fn fetch_uuids(
        &self,
        _s: String,
        _a: String,
        _t: u8,
    ) -> Result<Vec<String>, BluetoothError> {
        Ok(vec![SPP_UUID.to_owned()])
    }
    async fn gatt_connect(
        &self,
        _s: String,
        _a: String,
        _t: u8,
    ) -> Result<NativeGattSessionInfo, BluetoothError> {
        Ok(NativeGattSessionInfo {
            conn_id: "interop-1".to_owned(),
            mtu: 247,
            database: NativeGattDatabase {
                services: vec![NativeGattService {
                    start_handle: 0x0010,
                    end_handle: 0x0012,
                    uuid: "0000180f-0000-1000-8000-00805f9b34fb".to_owned(),
                    primary: true,
                    instance_id: 0,
                    characteristics: vec![NativeGattCharacteristic {
                        declaration_handle: 0x0011,
                        value_handle: 0x0012,
                        uuid: "00002a19-0000-1000-8000-00805f9b34fb".to_owned(),
                        properties: 0x02,
                        permissions: 0,
                        instance_id: 0,
                        descriptors: Vec::new(),
                    }],
                }],
            },
        })
    }
    fn gatt_disconnect(&self, _s: String, _c: String) {}
    async fn gatt_read(&self, _s: String, _c: String, _h: u32) -> NativeGattReadResult {
        NativeGattReadResult {
            att_status: 0,
            value: vec![0x64],
        }
    }
    async fn gatt_write(&self, _s: String, _c: String, _h: u32, _v: Vec<u8>, _w: bool) -> u32 {
        0
    }
    async fn gatt_set_notify(&self, _s: String, _c: String, _h: u32, _n: bool, _i: bool) -> u32 {
        0
    }
    async fn set_advertising(
        &self,
        _s: String,
        _p: NativeAdvertisingParams,
    ) -> Result<(), BluetoothError> {
        Ok(())
    }
    async fn sync_gatt_server(
        &self,
        _s: String,
        _d: NativeGattDatabase,
    ) -> Result<(), BluetoothError> {
        Ok(())
    }
    fn gatt_server_reply(&self, _s: String, _r: u32, _st: u32, _v: Vec<u8>) {}
    fn gatt_server_notify(&self, _s: String, _a: String, _h: u32, _v: Vec<u8>, _i: bool) {}
    async fn open_stream(
        &self,
        _s: String,
        _t: u8,
        address: String,
        _u: String,
        _p: u32,
        _sec: bool,
        stream: Arc<NativeStreamHandle>,
    ) -> Result<NativeStreamReady, BluetoothError> {
        tokio::spawn(async move {
            while let Some(data) = stream.recv().await {
                if !stream.send([b"rust:".as_slice(), &data].concat()).await {
                    break;
                }
            }
        });
        Ok(NativeStreamReady {
            mtu: 512,
            peer_address: address,
            peer_address_type: 0,
        })
    }
    async fn listen_stream(
        &self,
        _s: String,
        listener_id: u64,
        _t: u8,
        _u: String,
        _n: String,
        _sec: bool,
    ) -> Result<u32, BluetoothError> {
        if let Some(srv) = self.server.get().cloned() {
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                srv.push_incoming_stream(
                    listener_id,
                    55,
                    "AA:BB:CC:DD:EE:FF",
                    ADDR_TYPE_LE_PUBLIC,
                    517,
                );
            });
        }
        Ok(0x0081)
    }
    fn close_listener(&self, _s: String, _lid: u64) {}
    async fn accept_stream(
        &self,
        _s: String,
        _incoming_id: u64,
        stream: Arc<NativeStreamHandle>,
    ) -> Result<(), BluetoothError> {
        tokio::spawn(async move {
            while let Some(data) = stream.recv().await {
                if !stream.send([b"acc:".as_slice(), &data].concat()).await {
                    break;
                }
            }
        });
        Ok(())
    }
    fn release_session(&self, _s: String) {}
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let sock_path = PathBuf::from(std::env::args().nth(1).expect("socket path arg"));
    let host = Arc::new(InteropHost {
        server: OnceLock::new(),
    });
    let initial = NativeAdapterInfo {
        address: "11:22:33:44:55:66".to_owned(),
        name: "Interop BT".to_owned(),
        available: true,
        powered: true,
        permission_granted: true,
        le_supported: true,
        le_peripheral_supported: true,
        ..NativeAdapterInfo::default()
    };
    let srv = BluetoothServer::start(
        sock_path,
        initial,
        Arc::clone(&host) as Arc<dyn BluetoothHost>,
        &tokio::runtime::Handle::current(),
    )
    .expect("start interop server");
    let _ = host.server.set(Arc::clone(&srv));
    println!("READY");
    let _ = std::io::stdout().flush();

    let srv_cmd = Arc::clone(&srv);
    let _ = tokio::task::spawn_blocking(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            match line.trim() {
                "PUSH_OFF" => srv_cmd.push_adapter_changed(&NativeAdapterInfo {
                    address: "01:02:03:04:05:06".to_owned(),
                    available: true,
                    powered: false,
                    permission_granted: true,
                    ..NativeAdapterInfo::default()
                }),
                "SESSIONS" => {
                    println!("SESSIONS {}", srv_cmd.active_session_count());
                    let _ = std::io::stdout().flush();
                }
                _ => {}
            }
        }
    })
    .await;
    srv.shutdown().await;
}
