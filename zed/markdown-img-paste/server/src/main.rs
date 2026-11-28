mod clipboard;
mod config;
mod handler;
mod insert;
mod named;
mod naming;
mod paste;
mod process;
mod remote;

use lsp_server::Connection;

fn main() -> Result<(), Box<dyn std::error::Error + Sync + Send>> {
    if std::env::args().any(|a| a == "--probe-clipboard") {
        match clipboard::read() {
            Ok(clipboard::ClipboardContent::Pixels(i)) => println!("{}x{}", i.width, i.height),
            Ok(clipboard::ClipboardContent::Files(f)) => println!("files: {f:?}"),
            Ok(clipboard::ClipboardContent::Urls(u)) => println!("urls: {u:?}"),
            Err(e) => println!("{e}"),
        }
        return Ok(());
    }
    let (conn, io_threads) = Connection::stdio();
    handler::serve(&conn)?;
    drop(conn);
    io_threads.join()?;
    Ok(())
}
