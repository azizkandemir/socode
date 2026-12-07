//! Release notes for release CI (docs/native/release.md).
//!
//! `socode-whats-new check FILE` validates `whats-new/<version>.md`;
//! `socode-whats-new appcast FILE` prints the appcast item's description
//! (the highlights as an HTML list); `socode-whats-new highlights FILE`
//! prints one highlight per line; `socode-whats-new body FILE` prints the
//! Markdown after the front matter (for the GitHub release).
use monocode_core::whats_new;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, file) = match args.as_slice() {
        [command, file] => (command.as_str(), file),
        _ => usage(),
    };
    let text = std::fs::read_to_string(file).unwrap_or_else(|e| {
        eprintln!("Cannot read {file}: {e}");
        std::process::exit(1);
    });
    let version = std::path::Path::new(file)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let notes = whats_new::parse(&version, &text).unwrap_or_else(|e| {
        eprintln!("{file}: {e}");
        std::process::exit(1);
    });
    match command {
        "check" => println!(
            "{file}: {} highlights{}",
            notes.highlights.len(),
            if notes.critical { ", critical" } else { "" }
        ),
        "appcast" => println!("{}", whats_new::appcast_description(&notes.highlights)),
        "highlights" => {
            for line in notes.highlights {
                println!("{line}");
            }
        }
        "body" => print!("{}", notes.body),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("usage: socode-whats-new check|appcast|highlights|body whats-new/<version>.md");
    std::process::exit(2);
}
