//! The formatter on every Spark script in the repository: it must keep the
//! token stream exactly (it only moves whitespace between lines), be
//! idempotent, and leave the repository's own scripts — written by hand in
//! the house style — unchanged.

use spark::format::format_source;
use spark::lexer::{TokenKind, tokenize};
use std::path::{Path, PathBuf};

fn scripts(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        if p.is_dir() {
            if name != "target" && !name.starts_with('.') {
                scripts(&p, out);
            }
        } else if name.ends_with(".spk") {
            out.push(p);
        }
    }
}

/// Tokens with their source text (spans move, text and kinds must not).
fn tokens(src: &str) -> Vec<(TokenKind, String)> {
    tokenize(src)
        .0
        .into_iter()
        .filter(|t| !matches!(t.kind, TokenKind::Newline | TokenKind::Eof))
        .map(|t| {
            let text = src[t.span.start as usize..t.span.end as usize].to_string();
            (t.kind, text)
        })
        .collect()
}

#[test]
fn formatting_every_repository_script_keeps_its_tokens() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    scripts(&root.join("projects"), &mut files);
    scripts(&root.join("crates"), &mut files);
    assert!(files.len() > 20, "found {} scripts", files.len());
    let mut changed = Vec::new();
    let mut formatted = 0;
    for f in &files {
        let src = std::fs::read_to_string(f).unwrap();
        let Some(out) = format_source(&src) else {
            continue;
        };
        formatted += 1;
        assert_eq!(tokens(&src), tokens(&out), "{}", f.display());
        assert_eq!(
            format_source(&out).as_deref(),
            Some(out.as_str()),
            "not idempotent: {}",
            f.display()
        );
        if out != src && f.starts_with(root.join("projects")) {
            changed.push(f.display().to_string());
        }
    }
    assert!(
        formatted * 10 >= files.len() * 9,
        "{formatted} of {}",
        files.len()
    );
    assert!(changed.is_empty(), "the formatter changes: {changed:#?}");
}
