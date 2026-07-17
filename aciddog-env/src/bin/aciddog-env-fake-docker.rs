//! Deterministic docker stand-in for e2e tests. Appends every invocation to
//! `$FAKE_DOCKER_LOG` and mimics the docker subcommands the provider uses.
//! Container liveness is tracked in `$FAKE_DOCKER_STATE` (one name per line).

use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(log) = std::env::var("FAKE_DOCKER_LOG") {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .expect("open fake docker log");
        writeln!(f, "{}", args.join(" ")).unwrap();
    }
    let state = std::env::var("FAKE_DOCKER_STATE").unwrap_or_default();
    let running = |name: &str| -> bool {
        std::fs::read_to_string(&state)
            .unwrap_or_default()
            .lines()
            .any(|l| l == name)
    };
    match args.first().map(String::as_str) {
        Some("run") => {
            let name = args
                .iter()
                .position(|a| a == "--name")
                .and_then(|i| args.get(i + 1))
                .cloned()
                .unwrap_or_default();
            if !state.is_empty() {
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&state)
                    .unwrap();
                writeln!(f, "{name}").unwrap();
            }
            println!("{}", "c".repeat(12));
        }
        Some("inspect") => {
            let name = args.last().cloned().unwrap_or_default();
            if running(&name) {
                println!("true");
            } else {
                eprintln!("Error: No such container: {name}");
                std::process::exit(1);
            }
        }
        Some("rm") => {
            let name = args.last().cloned().unwrap_or_default();
            if !state.is_empty() {
                let remaining: Vec<String> = std::fs::read_to_string(&state)
                    .unwrap_or_default()
                    .lines()
                    .filter(|l| *l != name)
                    .map(str::to_owned)
                    .collect();
                std::fs::write(&state, remaining.join("\n") + "\n").unwrap();
            }
            println!("{name}");
        }
        Some("port") => {
            println!("127.0.0.1:49321");
        }
        other => {
            eprintln!("fake docker: unhandled {other:?}");
            std::process::exit(2);
        }
    }
}
