//! Sidecar binary: reads JSON commands from stdin, writes frames to stdout.
//! Exits when stdin closes, so it never outlives the plugin.

use std::io::{BufRead, BufReader, Read};

use bdfv_sidecar::protocol::Server;

/// Longest command line accepted.
const MAX_LINE: usize = 1 << 20;

fn main() {
    let server = Server::new(std::io::stdout(), || std::process::exit(0));
    let mut stdin = BufReader::new(std::io::stdin());
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match (&mut stdin)
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut buf)
        {
            Ok(0) => break,
            Err(_) => break,
            Ok(_) => {}
        }
        if buf.len() > MAX_LINE && buf.last() != Some(&b'\n') {
            // Too long: discard through the next newline.
            let mut eof = false;
            loop {
                buf.clear();
                match (&mut stdin)
                    .take(MAX_LINE as u64)
                    .read_until(b'\n', &mut buf)
                {
                    Ok(0) | Err(_) => {
                        eof = true;
                        break;
                    }
                    Ok(_) if buf.last() == Some(&b'\n') => break,
                    Ok(_) => {}
                }
            }
            server.reject("command line too long");
            if eof {
                break;
            }
            continue;
        }
        match std::str::from_utf8(&buf) {
            Ok(l) => {
                let l = l.trim();
                if !l.is_empty() {
                    server.dispatch(l);
                }
            }
            Err(_) => server.reject("invalid UTF-8 in command"),
        }
    }
    // EOF: cancel running work, then wait for every queued reply to be written.
    server.finish();
    std::process::exit(0);
}
