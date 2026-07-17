//! Deterministic vmlab stand-in for e2e tests. Appends `cwd :: argv` to
//! `$FAKE_VMLAB_LOG`; labs are "running" when `.fake-vmlab-up` exists in cwd.

use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cwd = std::env::current_dir().unwrap_or_default();
    if let Ok(log) = std::env::var("FAKE_VMLAB_LOG") {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .expect("open fake vmlab log");
        writeln!(f, "{} :: {}", cwd.display(), args.join(" ")).unwrap();
    }
    let marker = cwd.join(".fake-vmlab-up");
    match args.first().map(String::as_str) {
        Some("up") => {
            std::fs::write(&marker, b"up").unwrap();
            println!("lab up");
        }
        Some("status") => {
            if marker.exists() {
                println!("vm box running");
            } else {
                println!("vm box stopped");
            }
        }
        Some("destroy") => {
            let _ = std::fs::remove_file(&marker);
            println!("destroyed");
        }
        Some("exec") => {
            println!("ok");
        }
        other => {
            eprintln!("fake vmlab: unhandled {other:?}");
            std::process::exit(2);
        }
    }
}
