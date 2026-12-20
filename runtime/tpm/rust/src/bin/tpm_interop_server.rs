//! Standalone host test server for Go `godbus` <-> Rust `zbus` TPM 2.0 interop tests.

use std::{
    collections::HashMap,
    io::{BufRead, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
};

use asl_tpm::session::{StateBackend, TpmServer};

struct InteropBackend {
    blobs: Mutex<HashMap<String, Vec<u8>>>,
    seal_key: u8,
}

impl StateBackend for InteropBackend {
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.blobs.lock().unwrap().get(name).cloned())
    }

    fn store(&self, name: &str, data: &[u8]) -> Result<(), String> {
        self.blobs
            .lock()
            .unwrap()
            .insert(name.to_owned(), data.to_vec());
        Ok(())
    }

    fn delete(&self, name: &str, must_exist: bool) -> Result<(), String> {
        let removed = self.blobs.lock().unwrap().remove(name).is_some();
        if must_exist && !removed {
            return Err(format!("missing {name}"));
        }
        Ok(())
    }

    fn seal_checkpoint(&self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        Ok(plaintext.iter().map(|b| b ^ self.seal_key).collect())
    }

    fn unseal_checkpoint(&self, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        Ok(ciphertext.iter().map(|b| b ^ self.seal_key).collect())
    }
}

fn main() {
    let sock_path = PathBuf::from(std::env::args().nth(1).expect("socket path arg"));
    let seal_key = std::env::args()
        .nth(2)
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(0x5A);
    let backend = Arc::new(InteropBackend {
        blobs: Mutex::new(HashMap::new()),
        seal_key,
    });
    let server = TpmServer::open(sock_path, backend).expect("start tpm interop server");
    println!("READY");
    let _ = std::io::stdout().flush();

    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        if line.trim() == "QUIT" {
            break;
        }
    }
    server.close();
}
