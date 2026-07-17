//! Deterministic docker stand-in for e2e tests. Appends every invocation to
//! `$FAKE_DOCKER_LOG` and mimics the `docker compose` subcommands the model
//! daemon uses. Running projects are tracked in `$FAKE_DOCKER_STATE` (one
//! project name per line).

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
    if args.first().map(String::as_str) != Some("compose") {
        eprintln!("fake docker: unhandled {:?}", args.first());
        std::process::exit(2);
    }
    let flag = |name: &str| -> Option<String> {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let project = flag("-p").unwrap_or_default();
    let state = std::env::var("FAKE_DOCKER_STATE").unwrap_or_default();
    let running = || -> bool {
        std::fs::read_to_string(&state)
            .unwrap_or_default()
            .lines()
            .any(|l| l == project)
    };
    // The verb is the first arg that isn't a -f/-p flag or its value.
    let mut verb = "";
    let mut skip = false;
    for (i, a) in args.iter().enumerate().skip(1) {
        if skip {
            skip = false;
            continue;
        }
        if a == "-f" || a == "-p" {
            skip = true;
            continue;
        }
        verb = &args[i];
        break;
    }
    match verb {
        "up" => {
            if std::env::var("FAKE_DOCKER_FAIL_UP").is_ok() {
                eprintln!("fake docker: up forced to fail");
                std::process::exit(1);
            }
            if !state.is_empty() && !running() {
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&state)
                    .unwrap();
                writeln!(f, "{project}").unwrap();
            }
        }
        "ps" => {
            if running() {
                println!(
                    "{{\"Name\":\"{project}-runner-1\",\"State\":\"running\",\"Health\":\"\"}}"
                );
            }
        }
        "logs" => {
            println!("runner-1  | fake model server listening");
        }
        "down" => {
            if !state.is_empty() {
                let remaining: Vec<String> = std::fs::read_to_string(&state)
                    .unwrap_or_default()
                    .lines()
                    .filter(|l| *l != project)
                    .map(str::to_owned)
                    .collect();
                std::fs::write(&state, remaining.join("\n") + "\n").unwrap();
            }
        }
        other => {
            eprintln!("fake docker compose: unhandled {other:?}");
            std::process::exit(2);
        }
    }
}
