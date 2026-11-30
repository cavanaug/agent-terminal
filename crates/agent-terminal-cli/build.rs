//! Embed every file under the repository's `skills/` directory so that
//! `agent-terminal skill` ships the docs inside the binary. A new file under
//! `skills/` is picked up automatically.

use std::path::{Path, PathBuf};

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.join("../../skills");
    let root = root
        .canonicalize()
        .unwrap_or_else(|e| panic!("cannot find {}: {e}", root.display()));
    println!("cargo:rerun-if-changed={}", root.display());

    let mut files = Vec::new();
    collect(&root, &mut files);
    let mut docs: Vec<(String, PathBuf)> = files
        .into_iter()
        .map(|path| {
            let rel = path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            (doc_name(&rel), path)
        })
        .collect();
    docs.sort();

    let mut out = String::from(
        "/// Bundled docs: (name, path relative to `skills/`, content).\n\
         pub static DOCS: &[(&str, &str, &str)] = &[\n",
    );
    for (name, path) in &docs {
        let rel = path.strip_prefix(&root).unwrap().to_string_lossy();
        out.push_str(&format!(
            "    ({name:?}, {rel:?}, include_str!({:?})),\n",
            path.display().to_string()
        ));
    }
    out.push_str("];\n");
    let dest = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("skills.rs");
    std::fs::write(dest, out).unwrap();
}

/// `X/SKILL.md` → `X`; other `.md` files lose the extension; anything else
/// keeps its name.
fn doc_name(rel: &str) -> String {
    if let Some(dir) = rel.strip_suffix("/SKILL.md") {
        dir.to_string()
    } else if let Some(stem) = rel.strip_suffix(".md") {
        stem.to_string()
    } else {
        rel.to_string()
    }
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        {
            continue;
        }
        if path.is_dir() {
            collect(&path, files);
        } else {
            files.push(path);
        }
    }
}
