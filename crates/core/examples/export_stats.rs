//! Export the demo history's statistics answers as JSON files for the UI
//! fixture (`crates/app/ui/fixture/stats/`):
//! `cargo run --offline -p seatswap-core --features fixtures --example export_stats -- <empty folder> <out folder>`

use std::path::PathBuf;

use seatswap_core::stats::fixture;

fn main() -> Result<(), String> {
    let mut arguments = std::env::args_os().skip(1);
    let Some(history_dir) = arguments.next() else {
        return Err("usage: export_stats <empty folder> <out folder>".to_string());
    };
    let Some(out_dir) = arguments.next() else {
        return Err("usage: export_stats <empty folder> <out folder>".to_string());
    };
    if arguments.next().is_some() {
        return Err("usage: export_stats <empty folder> <out folder>".to_string());
    }
    let history_dir = PathBuf::from(history_dir);
    let out_dir = PathBuf::from(out_dir);
    std::fs::create_dir_all(&out_dir)
        .map_err(|error| format!("cannot create {}: {error}", out_dir.display()))?;

    let files = fixture::demo_pages(&history_dir)?;
    for (name, content) in files {
        let path = out_dir.join(&name);
        std::fs::write(&path, content)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
        println!("{}", path.display());
    }
    Ok(())
}
