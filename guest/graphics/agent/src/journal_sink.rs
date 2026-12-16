//! Minimal `/run/systemd/journal/stdout` stream sink so unmodified session wrappers that call
//! `systemd-cat` (such as Debian's `phosh-session`) work without a running `systemd-journald`.
//!
//! Runs a single non-blocking `poll()` loop over the listener and up to `MAX_JOURNAL_CLIENTS`
//! active client streams instead of spawning an unbounded OS thread per connection.

const HEADER_LINES: u8 = 7;
const MAX_LINE_BYTES: usize = 64 * 1024;

struct JournalParser {
    tag: String,
    header_lines: u8,
    buf: Vec<u8>,
}

impl JournalParser {
    fn new() -> Self {
        Self {
            tag: String::from("session"),
            header_lines: 0,
            buf: Vec::new(),
        }
    }

    fn feed(&mut self, chunk: &[u8], emit: &mut impl FnMut(&str, &str)) {
        self.buf.extend_from_slice(chunk);
        while let Some(nl) = self.buf.iter().position(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(&self.buf[..=nl]).into_owned();
            self.buf.drain(..=nl);
            self.process_line(&line, emit);
        }
        if self.buf.len() >= MAX_LINE_BYTES {
            let partial = String::from_utf8_lossy(&self.buf).into_owned();
            self.buf.clear();
            if self.header_lines < HEADER_LINES {
                self.process_line(&partial, emit);
            } else {
                emit(&self.tag, &format!("{partial}\n"));
            }
        }
    }

    fn finish(&mut self, emit: &mut impl FnMut(&str, &str)) {
        if self.header_lines >= HEADER_LINES && !self.buf.is_empty() {
            let tail = String::from_utf8_lossy(&self.buf).into_owned();
            self.buf.clear();
            emit(&self.tag, &format!("{tail}\n"));
        }
    }

    fn process_line(&mut self, line: &str, emit: &mut impl FnMut(&str, &str)) {
        if self.header_lines == 0 {
            let ident = line.trim();
            if !ident.is_empty() {
                self.tag = ident.to_owned();
            }
            self.header_lines = 1;
        } else if self.header_lines < HEADER_LINES {
            self.header_lines += 1;
        } else {
            emit(&self.tag, line);
        }
    }
}

#[cfg(target_os = "linux")]
pub fn start() {
    use std::fs;
    use std::io::{self, Read};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};

    use rustix::event::{PollFd, PollFlags, poll};

    const SOCKET_PATH: &str = "/run/systemd/journal/stdout";
    const MAX_JOURNAL_CLIENTS: usize = 64;

    struct Client {
        stream: UnixStream,
        parser: JournalParser,
    }

    if UnixStream::connect(SOCKET_PATH).is_ok() {
        return;
    }
    if fs::create_dir_all("/run/systemd/journal").is_err() {
        return;
    }
    let _ = fs::remove_file(SOCKET_PATH);
    let Ok(listener) = UnixListener::bind(SOCKET_PATH) else {
        return;
    };
    if listener.set_nonblocking(true).is_err() {
        return;
    }
    let _ = fs::set_permissions(SOCKET_PATH, PermissionsExt::from_mode(0o666));

    let _ = std::thread::Builder::new()
        .name("asl-journal-sink".into())
        .spawn(move || {
            let mut clients: Vec<Client> = Vec::new();
            let mut read_buf = [0u8; 4096];
            let mut emit = |tag: &str, line: &str| eprint!("[{tag}] {line}");

            loop {
                let (accept_ready, ready_clients) = {
                    let mut pfds = Vec::with_capacity(1 + clients.len());
                    pfds.push(PollFd::new(&listener, PollFlags::IN));
                    for client in &clients {
                        pfds.push(PollFd::new(&client.stream, PollFlags::IN));
                    }
                    match poll(&mut pfds, None) {
                        Ok(_) => {}
                        Err(rustix::io::Errno::INTR) => continue,
                        Err(_) => return,
                    }
                    let accept_ready = !pfds[0].revents().is_empty();
                    let ready_clients: Vec<usize> = pfds[1..]
                        .iter()
                        .enumerate()
                        .filter_map(|(idx, pfd)| (!pfd.revents().is_empty()).then_some(idx))
                        .collect();
                    (accept_ready, ready_clients)
                };

                let mut dead_clients = Vec::new();
                for idx in ready_clients {
                    let client = &mut clients[idx];
                    loop {
                        match client.stream.read(&mut read_buf) {
                            Ok(n) if n > 0 => client.parser.feed(&read_buf[..n], &mut emit),
                            Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                            Ok(_) | Err(_) => {
                                client.parser.finish(&mut emit);
                                dead_clients.push(idx);
                                break;
                            }
                        }
                    }
                }
                for idx in dead_clients.into_iter().rev() {
                    clients.swap_remove(idx);
                }

                if accept_ready {
                    loop {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                if clients.len() < MAX_JOURNAL_CLIENTS
                                    && stream.set_nonblocking(true).is_ok()
                                {
                                    clients.push(Client {
                                        stream,
                                        parser: JournalParser::new(),
                                    });
                                }
                            }
                            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                            Err(_) => break,
                        }
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_strips_seven_line_header_and_tags_body_lines() {
        let mut parser = JournalParser::new();
        let mut emitted = Vec::new();
        let mut collect = |tag: &str, line: &str| emitted.push(format!("[{tag}] {line}"));

        let stream = b"phosh\n\n6\n0\n0\n0\n0\nhello world\nsecond";
        parser.feed(&stream[..10], &mut collect);
        parser.feed(&stream[10..], &mut collect);
        parser.finish(&mut collect);

        assert_eq!(emitted, vec!["[phosh] hello world\n", "[phosh] second\n"]);
    }

    #[test]
    fn parser_defaults_empty_identifier_to_session() {
        let mut parser = JournalParser::new();
        let mut emitted = Vec::new();
        let mut collect = |tag: &str, line: &str| emitted.push(format!("[{tag}] {line}"));

        parser.feed(b"\n\n6\n0\n0\n0\n0\nmsg\n", &mut collect);
        assert_eq!(emitted, vec!["[session] msg\n"]);
    }
}
