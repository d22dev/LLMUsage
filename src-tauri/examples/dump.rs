//! Prints what the collectors find on this computer: `cargo run --example dump -- <database>`.
//! Handy when adding a provider or checking totals. Add `--limits` to read live limits too.

use std::time::Instant;

use llm_usage::{history, limits, store::Store};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().expect("usage: dump <database> [--limits]");
    let mut store = Store::open(path.as_ref())?;
    let started = Instant::now();
    let problems = history::collect(&mut store);
    eprintln!("scanned in {:?}; problems: {problems:?}", started.elapsed());
    for row in store.usage()? {
        println!("{}", serde_json::to_string(&row)?);
    }
    if args.iter().any(|arg| arg == "--limits") {
        limits::refresh(&store, &mut limits::Backoff::default())?;
        for provider in ["claude", "codex", "antigravity", "cursor", "copilot"] {
            let reading = store.get::<Option<limits::Reading>>(&limits::key(provider)).flatten();
            println!("{provider}: {}", serde_json::to_string(&reading)?);
        }
    }
    Ok(())
}
