mod clipboard;
mod config;
mod insert;
mod naming;
mod process;

fn main() {
    if std::env::args().any(|a| a == "--probe-clipboard") {
        match clipboard::read() {
            Ok(clipboard::ClipboardContent::Pixels(i)) => println!("{}x{}", i.width, i.height),
            Ok(clipboard::ClipboardContent::Files(f)) => println!("files: {f:?}"),
            Err(e) => println!("{e}"),
        }
    }
}
