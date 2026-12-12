//! The VS Code extension, built into the editor.
//!
//! The extension (`editors/vscode/`: grammar, language configuration and
//! a dependency-free language client) is compiled into the editor, which
//! writes it as a `.vsix` on demand: Preferences' "Install the VS Code
//! extension" button and `ember-editor vscode-extension --out <dir>` (the
//! distribution build) need neither a network, nor Node.js, nor a copy of
//! the repository, and the extension always matches the editor's language
//! server. `editors/vscode/package.py` writes the same archive for people
//! working on the extension itself.
//!
//! A `.vsix` is a zip: `[Content_Types].xml`, `extension.vsixmanifest`
//! and the extension's files under `extension/`. The few small files are
//! stored uncompressed, which every zip reader (VS Code's included)
//! accepts, so no compression library is needed.

use std::path::{Path, PathBuf};

/// The extension's files: path inside the extension, contents.
pub const FILES: &[(&str, &str)] = &[
    (
        "package.json",
        include_str!("../../../../editors/vscode/package.json"),
    ),
    (
        "README.md",
        include_str!("../../../../editors/vscode/README.md"),
    ),
    (
        "language-configuration.json",
        include_str!("../../../../editors/vscode/language-configuration.json"),
    ),
    (
        "syntaxes/spark.tmLanguage.json",
        include_str!("../../../../editors/vscode/syntaxes/spark.tmLanguage.json"),
    ),
    (
        "src/extension.js",
        include_str!("../../../../editors/vscode/src/extension.js"),
    ),
];

const CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension=".json" ContentType="application/json"/>
  <Default Extension=".js" ContentType="application/javascript"/>
  <Default Extension=".md" ContentType="text/markdown"/>
  <Default Extension=".vsixmanifest" ContentType="text/xml"/>
</Types>
"#;

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn package() -> serde_json::Value {
    serde_json::from_str(FILES[0].1).unwrap_or_default()
}

/// The extension's version (its `package.json`'s).
pub fn version() -> String {
    package()["version"].as_str().unwrap_or("0.0.0").to_string()
}

/// The `.vsix` file name (`ember-spark-0.1.0.vsix`).
pub fn file_name() -> String {
    let pkg = package();
    format!(
        "{}-{}.vsix",
        pkg["name"].as_str().unwrap_or("ember-spark"),
        version()
    )
}

/// The extension's identifier for `code --install-extension` and
/// `--list-extensions` (`ember-engine.ember-spark`).
pub fn extension_id() -> String {
    let pkg = package();
    format!(
        "{}.{}",
        pkg["publisher"].as_str().unwrap_or_default(),
        pkg["name"].as_str().unwrap_or_default()
    )
}

fn manifest() -> String {
    let pkg = package();
    let s = |k: &str| escape(pkg[k].as_str().unwrap_or_default());
    let list = |k: &str| {
        let v: Vec<&str> = pkg[k]
            .as_array()
            .map(|a| a.iter().filter_map(serde_json::Value::as_str).collect())
            .unwrap_or_default();
        v
    };
    let mut tags = list("keywords");
    tags.push("spark");
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<PackageManifest Version="2.0.0" xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011" xmlns:d="http://schemas.microsoft.com/developer/vsx-schema-design/2011">
  <Metadata>
    <Identity Language="en-US" Id="{name}" Version="{version}" Publisher="{publisher}" />
    <DisplayName>{display}</DisplayName>
    <Description xml:space="preserve">{description}</Description>
    <Tags>{tags}</Tags>
    <Categories>{categories}</Categories>
    <GalleryFlags>Public</GalleryFlags>
    <Properties>
      <Property Id="Microsoft.VisualStudio.Code.Engine" Value="{engine}" />
      <Property Id="Microsoft.VisualStudio.Code.ExtensionDependencies" Value="" />
      <Property Id="Microsoft.VisualStudio.Code.ExtensionPack" Value="" />
      <Property Id="Microsoft.VisualStudio.Code.ExtensionKind" Value="workspace" />
      <Property Id="Microsoft.VisualStudio.Code.LocalizedLanguages" Value="" />
      <Property Id="Microsoft.VisualStudio.Services.GitHubFlavoredMarkdown" Value="true" />
    </Properties>
  </Metadata>
  <Installation>
    <InstallationTarget Id="Microsoft.VisualStudio.Code" />
  </Installation>
  <Dependencies />
  <Assets>
    <Asset Type="Microsoft.VisualStudio.Code.Manifest" Path="extension/package.json" Addressable="true" />
    <Asset Type="Microsoft.VisualStudio.Services.Content.Details" Path="extension/README.md" Addressable="true" />
  </Assets>
</PackageManifest>
"#,
        name = s("name"),
        version = s("version"),
        publisher = s("publisher"),
        display = s("displayName"),
        description = s("description"),
        tags = escape(&tags.join(",")),
        categories = escape(&list("categories").join(",")),
        engine = escape(pkg["engines"]["vscode"].as_str().unwrap_or("*")),
    )
}

/// CRC-32 (IEEE) of `data`, as zip stores it.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A zip of `entries` (name, data), stored uncompressed. The entries are
/// a few kilobytes: far from any of the format's 32-bit limits.
fn zip(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    // 1 January 2024, 00:00 (a fixed date keeps the archive reproducible).
    let (time, date) = (0u16, ((2024 - 1980) << 9 | 1 << 5 | 1) as u16);
    for (name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let size = data.len() as u32;
        let name_len = name.len() as u16;
        // Local file header.
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 names
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&time.to_le_bytes());
        out.extend_from_slice(&date.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        // Central directory record.
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // made by
        central.extend_from_slice(&20u16.to_le_bytes()); // needed
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&time.to_le_bytes());
        central.extend_from_slice(&date.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&[0; 12]); // extra, comment, disk, attributes
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let central_offset = out.len() as u32;
    let central_len = central.len() as u32;
    out.extend_from_slice(&central);
    let n = entries.len() as u16;
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]); // disk numbers
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&central_len.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// The `.vsix` archive.
pub fn vsix_bytes() -> Vec<u8> {
    let mut entries = vec![
        (
            "[Content_Types].xml".to_string(),
            CONTENT_TYPES.as_bytes().to_vec(),
        ),
        (
            "extension.vsixmanifest".to_string(),
            manifest().into_bytes(),
        ),
    ];
    entries.extend(
        FILES
            .iter()
            .map(|(p, t)| (format!("extension/{p}"), t.as_bytes().to_vec())),
    );
    zip(&entries)
}

/// Writes the `.vsix` into `dir` (created if needed) and returns its path.
///
/// # Errors
/// Creating the folder or writing the file failed.
pub fn write_vsix(dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(file_name());
    ember_runtime::core::fsutil::atomic_write(&path, &vsix_bytes())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn the_archive_lists_every_file_with_its_contents() {
        let bytes = vsix_bytes();
        // End of central directory: entry count.
        let eocd = bytes.len() - 22;
        assert_eq!(&bytes[eocd..eocd + 4], &0x0605_4b50u32.to_le_bytes());
        let n = u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]) as usize;
        assert_eq!(n, FILES.len() + 2);
        // Each local entry: name and stored data.
        let mut at = 0;
        let mut names = Vec::new();
        for _ in 0..n {
            assert_eq!(&bytes[at..at + 4], &0x0403_4b50u32.to_le_bytes());
            let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
            let size = u32_at(at + 18) as usize;
            let name_len = u16::from_le_bytes([bytes[at + 26], bytes[at + 27]]) as usize;
            let name = std::str::from_utf8(&bytes[at + 30..at + 30 + name_len]).unwrap();
            let data = &bytes[at + 30 + name_len..at + 30 + name_len + size];
            assert_eq!(u32_at(at + 14), crc32(data), "{name}");
            names.push(name.to_string());
            at += 30 + name_len + size;
        }
        assert!(names.contains(&"extension/package.json".to_string()));
        assert!(names.contains(&"extension.vsixmanifest".to_string()));
        let m = manifest();
        assert!(m.contains(r#"Id="ember-spark""#), "{m}");
        assert!(m.contains(&format!(r#"Version="{}""#, version())));
        assert_eq!(extension_id(), "ember-engine.ember-spark");
        assert_eq!(file_name(), format!("ember-spark-{}.vsix", version()));

        let dir = tempfile::tempdir().unwrap();
        let p = write_vsix(&dir.path().join("out")).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), bytes);
    }

    #[test]
    fn the_python_packager_ships_the_same_files() {
        let py = include_str!("../../../../editors/vscode/package.py");
        let start = py.find("FILES = [").unwrap();
        let end = start + py[start..].find(']').unwrap();
        let listed: Vec<&str> = py[start..end]
            .lines()
            .filter_map(|l| l.trim().strip_prefix('"'))
            .filter_map(|l| l.split('"').next())
            .collect();
        let ours: Vec<&str> = FILES.iter().map(|(p, _)| *p).collect();
        assert_eq!(listed, ours);
    }
}
