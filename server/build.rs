use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    if !dir.exists() {
        return;
    }
    let mut entries: Vec<_> = fs::read_dir(dir)
        .expect("failed to read web-dist directory")
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.path());

    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            println!("cargo:rerun-if-changed={}", path.display());
            collect_files(root, &path, out);
        } else if path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            let rel = path
                .strip_prefix(root)
                .expect("strip_prefix failed")
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let web_dist = manifest_dir.join("web-dist");
    println!("cargo:rerun-if-changed={}", web_dist.display());

    let mut files = Vec::new();
    collect_files(&web_dist, &web_dist, &mut files);

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let generated = out_dir.join("embedded_assets.rs");

    let mut code = String::from(
        "pub fn get_embedded_asset(path: &str) -> Option<&'static [u8]> {\n    match path {\n",
    );
    for (rel, abs) in &files {
        let abs_str = abs.to_string_lossy().replace('\\', "/");
        code.push_str(&format!(
            "        {:?} => Some(include_bytes!({:?})),\n",
            rel, abs_str
        ));
    }
    code.push_str("        _ => None,\n    }\n}\n");

    fs::write(&generated, code).expect("failed to write embedded_assets.rs");
}
