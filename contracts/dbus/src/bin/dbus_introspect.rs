//! Build-time exporter that emits freedesktop D-Bus Introspection XML directly from
//! `zbus` interfaces defined in `asl_dbus_contracts`.

use std::{env, fs, process};

fn main() {
    let mut args = env::args().skip(1);
    let Some(out_path) = args.next() else {
        eprintln!("usage: dbus-introspect <out.xml> <interface>...");
        process::exit(2);
    };
    let names: Vec<String> = args.collect();
    if names.is_empty() {
        eprintln!("dbus-introspect: at least one interface name is required");
        process::exit(2);
    }
    let xml = match asl_dbus_contracts::introspect_by_names(&names) {
        Ok(xml) => xml,
        Err(err) => {
            eprintln!("dbus-introspect: {err}");
            process::exit(1);
        }
    };
    if let Err(err) = fs::write(&out_path, xml) {
        eprintln!("dbus-introspect: write {out_path}: {err}");
        process::exit(1);
    }
}
