//! Print a bcrypt hash for a password, for use as HERDR_WEB_PASS_HASH.
//!
//!   cargo run --bin hash -- 'my secret'
//!   # or read from stdin:
//!   echo -n 'my secret' | cargo run --bin hash

use std::io::Read;

fn main() {
    let arg = std::env::args().nth(1);
    let password = match arg {
        Some(p) => p,
        None => {
            let mut buf = String::new();
            std::io::stdin()
                .read_to_string(&mut buf)
                .expect("read stdin");
            buf.trim_end_matches(['\n', '\r']).to_string()
        }
    };
    if password.is_empty() {
        eprintln!("usage: hash '<password>'   (or pipe the password on stdin)");
        std::process::exit(2);
    }
    let hash = bcrypt::hash(password, bcrypt::DEFAULT_COST).expect("hash");
    println!("{hash}");
}
