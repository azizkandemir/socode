//! Embeds every version's release notes (`whats-new/<version>.md` at the
//! repository root; README.md and other names are skipped) for
//! `whats_new::all`, as a list of `(version, include_str!(path))` pairs.
use std::{env, fs, path::PathBuf};

#[path = "src/whats_new/files.rs"]
mod files;

fn main() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let folder = manifest_dir.join("../../whats-new");
    println!("cargo:rerun-if-changed={}", folder.display());
    let mut notes: Vec<(String, PathBuf)> = fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let version = files::version_of(&name)?.to_owned();
            Some((version, entry.path()))
        })
        .collect();
    notes.sort();
    let mut code = String::from("&[\n");
    for (version, path) in &notes {
        println!("cargo:rerun-if-changed={}", path.display());
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        code.push_str(&format!(
            "    ({version:?}, include_str!({:?})),\n",
            path.to_string_lossy()
        ));
    }
    code.push_str("]\n");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("whats_new_all.rs");
    fs::write(out, code).unwrap();
}
