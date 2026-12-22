use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        _ => "application/octet-stream",
    }
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                let mut url_path = String::from("/");
                let rel_str = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                url_path.push_str(&rel_str);
                out.push((url_path, path));
            }
        }
    }
}

fn main() {
    let manifest_dir = match env::var("CARGO_MANIFEST_DIR") {
        Ok(val) => PathBuf::from(val),
        Err(err) => panic!("CARGO_MANIFEST_DIR missing: {err}"),
    };
    let out_dir = match env::var("OUT_DIR") {
        Ok(val) => PathBuf::from(val),
        Err(err) => panic!("OUT_DIR missing: {err}"),
    };
    let dist_dir = manifest_dir.join("../../web/dist");
    println!("cargo:rerun-if-changed={}", dist_dir.display());

    let mut files = Vec::new();
    if dist_dir.join("index.html").is_file() {
        collect_files(&dist_dir, &dist_dir, &mut files);
        files.sort_by(|a, b| a.0.cmp(&b.0));
    }

    let mut generated = String::from(
        "/// Embedded static assets compiled from `web/dist`.\n\
         pub const EMBEDDED_UI: &[(&str, &str, &[u8])] = &[\n",
    );
    for (url_path, file_path) in &files {
        let abs = file_path
            .canonicalize()
            .unwrap_or_else(|_| file_path.clone());
        let abs_str = abs.to_string_lossy().replace('\\', "/");
        // Strip Windows extended-length prefix if present.
        let clean_path = abs_str.strip_prefix("//?/").unwrap_or(&abs_str);
        let mime = mime_for(file_path);
        println!("cargo:rerun-if-changed={clean_path}");
        generated.push_str(&format!(
            "    ({url_path:?}, {mime:?}, include_bytes!({clean_path:?})),\n"
        ));
    }
    generated.push_str("];\n");

    let target = out_dir.join("embedded_ui.rs");
    if let Err(err) = fs::write(&target, generated) {
        panic!("failed to write {}: {err}", target.display());
    }
}
