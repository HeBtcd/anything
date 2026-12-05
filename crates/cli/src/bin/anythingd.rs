#![windows_subsystem = "windows"]

#[path = "../daemon.rs"]
mod daemon;

fn main() {
    let mut vol = "C".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--vol" {
            if let Some(v) = args.next() {
                vol = v;
            }
        }
    }
    if let Err(_e) = daemon::run(&vol) {
        std::process::exit(1);
    }
}
