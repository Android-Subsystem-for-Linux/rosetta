//! stdin/stdout 测试协议；只调用通用资源表，不新增产品 RPC。

use super::pressure::DescriptorPressure;
use shim::runtime::files::{FileResource, Table};
use std::{
    io::{self, BufRead, Write},
    sync::Arc,
};

pub(super) fn run(table: Arc<Table>) -> io::Result<()> {
    let mut held: Option<Arc<FileResource>> = None;
    let mut pressure = DescriptorPressure::new();
    let mut output = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["COUNT"] => writeln!(output, "COUNT {}", table.resource_count())?,
            ["HOLD", identity] => {
                held = Some(table.get(identity.parse().map_err(invalid)?)?);
                writeln!(output, "HELD")?;
            }
            ["HELD"] => {
                let resource = held.as_ref().ok_or_else(|| invalid("no held resource"))?;
                mapping(&mut output, resource)?;
            }
            ["DROP"] => {
                held = None;
                writeln!(output, "DROPPED")?;
            }
            ["WRITE", identity] => {
                let resource = table.get(identity.parse().map_err(invalid)?)?;
                let result = rustix::io::pwrite(resource.file().as_ref(), b"o", 0)
                    .map(|_| 0)
                    .unwrap_or_else(|error| error.raw_os_error());
                writeln!(output, "WRITE {result}")?;
            }
            ["LIMIT", limit] => {
                pressure.limit(limit.parse().map_err(invalid)?)?;
                writeln!(output, "LIMITED")?;
            }
            ["FDS", count] => {
                let count = count.parse().map_err(invalid)?;
                pressure.set_count(count)?;
                writeln!(output, "FDS {count}")?;
            }
            ["FILL"] => {
                pressure.fill()?;
                writeln!(output, "FILLED")?;
            }
            ["RESTORE"] => {
                pressure.restore()?;
                writeln!(output, "RESTORED")?;
            }
            [identity] => match table.get(identity.parse().map_err(invalid)?) {
                Ok(resource) => mapping(&mut output, &resource)?,
                Err(error) => match error.raw_os_error() {
                    Some(code) => writeln!(output, "MAPPING {code}")?,
                    None => return Err(error),
                },
            },
            _ => return Err(invalid("unknown stdio command")),
        }
        output.flush()?;
    }
    Ok(())
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, error.to_string())
}

fn mapping(output: &mut impl Write, resource: &FileResource) -> io::Result<()> {
    let mut bytes = [0u8; 64];
    let count = rustix::io::pread(resource.file().as_ref(), &mut bytes, 0)?;
    writeln!(
        output,
        "MAPPING 0 {}",
        String::from_utf8_lossy(&bytes[..count])
    )
}
