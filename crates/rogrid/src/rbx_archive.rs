use std::collections::HashSet;
use std::io::{Cursor, Read, Seek, Write};
use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::diagnostics::{Diagnostic, codes};

/// Maximum entries allowed inside a `.rbx` archive to prevent ZIP-bomb / resource exhaustion.
pub const MAX_ARCHIVE_ENTRIES: usize = 65_536;
/// Maximum `manifest.jsonl` size (16 MiB).
pub const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum serialized place object size extracted from a `.rbx` archive (256 MiB).
pub const MAX_PLACE_OBJECT_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum entry path length per the Roblox Archive (`.rbx`) specification.
pub const MAX_ENTRY_PATH_LEN: usize = 128;

/// Computes lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Computes lowercase hex SHA-256 digest of a file on disk (streaming).
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

#[derive(Debug, Clone)]
pub struct ExtractedPlacePayload {
    /// Logical path of the serialized place inside the archive (e.g. `"Place.rbxl"` or `"Place.rbxlx"`).
    pub logical_path: String,
    /// Raw `.rbxl` / `.rbxlx` / `.rbxm` / `.rbxmx` bytes.
    pub bytes: Vec<u8>,
}

#[derive(Debug, Deserialize)]
struct ManifestRecord {
    kind: String,
    version: Option<u64>,
    #[serde(rename = "digestAlgorithm")]
    digest_algorithm: Option<String>,
    #[serde(rename = "type")]
    package_type: Option<String>,
    place: Option<String>,
    path: Option<String>,
    #[serde(rename = "objectDigest")]
    object_digest: Option<String>,
    asset: Option<serde_json::Value>,
}

fn archive_err(path: &Path, message: impl Into<String>) -> Diagnostic {
    Diagnostic::error(codes::WORLD_INVALID_PLACE, message.into()).with_file(path.to_path_buf())
}

fn validate_entry_path(entry: &str, archive_path: &Path) -> Result<(), Diagnostic> {
    if entry.is_empty() || entry.len() > MAX_ENTRY_PATH_LEN {
        return Err(archive_err(
            archive_path,
            format!(
                "invalid `.rbx` archive `{}`: entry path `{entry}` violates length bounds (1..={MAX_ENTRY_PATH_LEN})",
                archive_path.display()
            ),
        ));
    }
    if entry.starts_with('/') || entry.contains('\\') || entry.contains('\0') {
        return Err(archive_err(
            archive_path,
            format!(
                "invalid `.rbx` archive `{}`: entry path `{entry}` must use relative forward-slash paths",
                archive_path.display()
            ),
        ));
    }
    for seg in entry.split('/') {
        if seg == "." || seg == ".." {
            return Err(archive_err(
                archive_path,
                format!(
                    "invalid `.rbx` archive `{}`: entry path `{entry}` contains prohibited relative segment `{seg}`",
                    archive_path.display()
                ),
            ));
        }
    }
    Ok(())
}

fn read_bounded_entry<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    name: &str,
    max_bytes: u64,
    archive_path: &Path,
) -> Result<Vec<u8>, Diagnostic> {
    let entry = zip.by_name(name).map_err(|e| {
        archive_err(
            archive_path,
            format!(
                "invalid `.rbx` archive `{}`: missing entry `{name}` ({e})",
                archive_path.display()
            ),
        )
    })?;

    if entry.compression() != CompressionMethod::Stored {
        return Err(archive_err(
            archive_path,
            format!(
                "invalid `.rbx` archive `{}`: entry `{name}` uses unsupported compression {:?} (spec requires ZIP STORE)",
                archive_path.display(),
                entry.compression()
            ),
        ));
    }
    if entry.size() > max_bytes {
        return Err(archive_err(
            archive_path,
            format!(
                "invalid `.rbx` archive `{}`: entry `{name}` exceeds maximum allowed size ({} > {max_bytes} bytes)",
                archive_path.display(),
                entry.size()
            ),
        ));
    }

    let mut out = Vec::with_capacity(entry.size().min(1024 * 1024) as usize);
    let mut limited = entry.take(max_bytes + 1);
    limited.read_to_end(&mut out).map_err(|e| {
        archive_err(
            archive_path,
            format!(
                "failed to read `{name}` from `.rbx` archive `{}`: {e}",
                archive_path.display()
            ),
        )
    })?;
    if (out.len() as u64) > max_bytes {
        return Err(archive_err(
            archive_path,
            format!(
                "invalid `.rbx` archive `{}`: entry `{name}` exceeded maximum allowed size ({max_bytes} bytes)",
                archive_path.display()
            ),
        ));
    }
    Ok(out)
}

/// Reads and validates a Roblox Archive (`.rbx`) file and extracts its embedded serialized place
/// (or model) payload from `manifest.jsonl` + `objects/<digest>`.
pub fn extract_place_from_rbx<R: Read + Seek>(
    reader: R,
    archive_path: &Path,
) -> Result<ExtractedPlacePayload, Diagnostic> {
    let mut zip = ZipArchive::new(reader).map_err(|e| {
        archive_err(
            archive_path,
            format!(
                "failed to open `.rbx` archive `{}` as ZIP container: {e}",
                archive_path.display()
            ),
        )
    })?;

    if zip.len() > MAX_ARCHIVE_ENTRIES {
        return Err(archive_err(
            archive_path,
            format!(
                "`.rbx` archive `{}` has {} entries, exceeding maximum ({MAX_ARCHIVE_ENTRIES})",
                archive_path.display(),
                zip.len()
            ),
        ));
    }

    // Validate all entry paths, duplicate names, and ZIP STORE compression up front against spec rules.
    let mut seen_zip_entries = HashSet::with_capacity(zip.len());
    for i in 0..zip.len() {
        let entry = zip.by_index_raw(i).map_err(|e| {
            archive_err(
                archive_path,
                format!(
                    "failed to inspect entry #{i} of `.rbx` archive `{}`: {e}",
                    archive_path.display()
                ),
            )
        })?;
        let name = entry.name().to_string();
        validate_entry_path(&name, archive_path)?;
        if !seen_zip_entries.insert(name.clone()) {
            return Err(archive_err(
                archive_path,
                format!(
                    "invalid `.rbx` archive `{}`: duplicate ZIP entry `{name}`",
                    archive_path.display()
                ),
            ));
        }
        if entry.compression() != CompressionMethod::Stored {
            return Err(archive_err(
                archive_path,
                format!(
                    "invalid `.rbx` archive `{}`: entry `{name}` uses unsupported compression {:?} (spec requires ZIP STORE)",
                    archive_path.display(),
                    entry.compression()
                ),
            ));
        }
    }

    let manifest_bytes =
        read_bounded_entry(&mut zip, "manifest.jsonl", MAX_MANIFEST_BYTES, archive_path)?;
    let manifest_str = std::str::from_utf8(&manifest_bytes).map_err(|e| {
        archive_err(
            archive_path,
            format!(
                "invalid `.rbx` archive `{}`: `manifest.jsonl` is not valid UTF-8 ({e})",
                archive_path.display()
            ),
        )
    })?;

    let mut records = Vec::new();
    for (idx, raw_line) in manifest_str.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let rec: ManifestRecord = serde_json::from_str(line).map_err(|e| {
            archive_err(
                archive_path,
                format!(
                    "invalid `.rbx` archive `{}`: `manifest.jsonl` line {} is not valid JSON ({e})",
                    archive_path.display(),
                    idx + 1
                ),
            )
        })?;
        records.push(rec);
    }

    if records.len() < 2 {
        return Err(archive_err(
            archive_path,
            format!(
                "invalid `.rbx` archive `{}`: `manifest.jsonl` must start with `header` and `package` records",
                archive_path.display()
            ),
        ));
    }

    // Record 0: header
    let header = &records[0];
    if header.kind != "header" {
        return Err(archive_err(
            archive_path,
            format!(
                "invalid `.rbx` archive `{}`: first `manifest.jsonl` record must have `kind = \"header\"`",
                archive_path.display()
            ),
        ));
    }
    if header.version != Some(1) {
        return Err(archive_err(
            archive_path,
            format!(
                "unsupported `.rbx` archive `{}`: manifest version {:?} (expected 1)",
                archive_path.display(),
                header.version
            ),
        ));
    }
    let digest_alg = header
        .digest_algorithm
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            archive_err(
                archive_path,
                format!(
                    "invalid `.rbx` archive `{}`: header record missing `digestAlgorithm`",
                    archive_path.display()
                ),
            )
        })?
        .to_string();

    // Record 1: package
    let package = &records[1];
    if package.kind != "package" {
        return Err(archive_err(
            archive_path,
            format!(
                "invalid `.rbx` archive `{}`: second `manifest.jsonl` record must have `kind = \"package\"`",
                archive_path.display()
            ),
        ));
    }
    let target_logical_path = package.place.clone();

    // Remaining records: content
    let mut seen_paths = HashSet::new();
    let mut matched: Option<(String, String)> = None;
    let mut fallback_place: Option<(String, String)> = None;

    for rec in &records[2..] {
        if rec.kind != "content" {
            return Err(archive_err(
                archive_path,
                format!(
                    "invalid `.rbx` archive `{}`: unexpected record kind `{}` after `package` (expected `content`)",
                    archive_path.display(),
                    rec.kind
                ),
            ));
        }
        if rec.object_digest.is_none() && rec.asset.is_none() {
            return Err(archive_err(
                archive_path,
                format!(
                    "invalid `.rbx` archive `{}`: `content` record must specify `objectDigest` or `asset`",
                    archive_path.display()
                ),
            ));
        }
        if let Some(p) = &rec.path {
            validate_entry_path(p, archive_path)?;
            if !seen_paths.insert(p.clone()) {
                return Err(archive_err(
                    archive_path,
                    format!(
                        "invalid `.rbx` archive `{}`: duplicate content path `{p}` in `manifest.jsonl`",
                        archive_path.display()
                    ),
                ));
            }
            if let Some(digest) = &rec.object_digest {
                if target_logical_path.as_deref() == Some(p.as_str()) {
                    matched = Some((p.clone(), digest.clone()));
                } else if fallback_place.is_none() {
                    let lower = p.to_ascii_lowercase();
                    if lower.ends_with(".rbxl")
                        || lower.ends_with(".rbxlx")
                        || lower.ends_with(".rbxm")
                        || lower.ends_with(".rbxmx")
                    {
                        fallback_place = Some((p.clone(), digest.clone()));
                    }
                }
            }
        }
    }

    let (logical_path, object_digest) = if let Some(target) = &target_logical_path {
        matched.ok_or_else(|| {
            archive_err(
                archive_path,
                format!(
                    "`.rbx` archive `{}` declares `package.place = \"{target}\"` but has no matching embedded `content` object with `objectDigest`",
                    archive_path.display()
                ),
            )
        })?
    } else {
        fallback_place.ok_or_else(|| {
            archive_err(
                archive_path,
                format!(
                    "`.rbx` archive `{}` contains no embedded place or model object (package type `{}`)",
                    archive_path.display(),
                    package.package_type.as_deref().unwrap_or("unknown")
                ),
            )
        })?
    };

    if object_digest.is_empty()
        || object_digest.contains('/')
        || object_digest.contains('\\')
        || object_digest == "."
        || object_digest == ".."
    {
        return Err(archive_err(
            archive_path,
            format!(
                "invalid `.rbx` archive `{}`: unsafe `objectDigest` `{object_digest}`",
                archive_path.display()
            ),
        ));
    }

    let object_entry = format!("objects/{object_digest}");
    validate_entry_path(&object_entry, archive_path)?;
    let bytes = read_bounded_entry(
        &mut zip,
        &object_entry,
        MAX_PLACE_OBJECT_BYTES,
        archive_path,
    )?;

    // Verify digest (only SHA-256 is supported by the `.rbx` v1 archive spec).
    let alg_norm = digest_alg.to_ascii_lowercase();
    if alg_norm != "sha256" && alg_norm != "sha-256" {
        return Err(archive_err(
            archive_path,
            format!(
                "unsupported `.rbx` archive `{}`: unsupported `digestAlgorithm` `{digest_alg}` (expected `sha256`)",
                archive_path.display()
            ),
        ));
    }
    let actual = sha256_hex(&bytes);
    if !actual.eq_ignore_ascii_case(&object_digest) {
        return Err(archive_err(
            archive_path,
            format!(
                "corrupt `.rbx` archive `{}`: SHA-256 digest mismatch for `{logical_path}` (manifest: `{object_digest}`, actual: `{actual}`)",
                archive_path.display()
            ),
        ));
    }

    Ok(ExtractedPlacePayload {
        logical_path,
        bytes,
    })
}

/// Packs serialized `.rbxl` (or `.rbxlx`) place bytes into a spec-compliant uncompressed `.rbx`
/// Roblox Archive container (`manifest.jsonl` + `objects/<sha256>`).
pub fn pack_place_to_rbx_bytes(
    rbxl_bytes: &[u8],
    inner_place_name: &str,
) -> anyhow::Result<Vec<u8>> {
    let digest = sha256_hex(rbxl_bytes);
    let manifest = format!(
        "{{\"kind\":\"header\",\"version\":1,\"digestAlgorithm\":\"sha256\"}}\n\
         {{\"kind\":\"package\",\"type\":\"place\",\"place\":{}}}\n\
         {{\"kind\":\"content\",\"path\":{},\"objectDigest\":\"{digest}\"}}\n",
        serde_json::to_string(inner_place_name)?,
        serde_json::to_string(inner_place_name)?,
    );

    let mut cursor = Cursor::new(Vec::with_capacity(rbxl_bytes.len() + manifest.len() + 512));
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

        zip.start_file("manifest.jsonl", opts)?;
        zip.write_all(manifest.as_bytes())?;

        zip.start_file(format!("objects/{digest}"), opts)?;
        zip.write_all(rbxl_bytes)?;

        zip.finish()?;
    }

    Ok(cursor.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rbx_round_trip_pack_and_extract() {
        let fake_rbxl = b"<roblox!fake-binary-place-payload>";
        let archive = pack_place_to_rbx_bytes(fake_rbxl, "Place.rbxl").unwrap();
        let extracted =
            extract_place_from_rbx(Cursor::new(archive), Path::new("maps/test.rbx")).unwrap();
        assert_eq!(extracted.logical_path, "Place.rbxl");
        assert_eq!(extracted.bytes, fake_rbxl);
    }

    #[test]
    fn rbx_rejects_corrupt_sha256_digest() {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zip.start_file("manifest.jsonl", opts).unwrap();
            zip.write_all(
                br#"{"kind":"header","version":1,"digestAlgorithm":"sha256"}
{"kind":"package","type":"place","place":"Place.rbxl"}
{"kind":"content","path":"Place.rbxl","objectDigest":"0000000000000000000000000000000000000000000000000000000000000000"}
"#,
            )
            .unwrap();
            zip.start_file(
                "objects/0000000000000000000000000000000000000000000000000000000000000000",
                opts,
            )
            .unwrap();
            zip.write_all(b"tampered").unwrap();
            zip.finish().unwrap();
        }
        let err = extract_place_from_rbx(Cursor::new(cursor.into_inner()), Path::new("bad.rbx"))
            .unwrap_err();
        assert!(err.message.contains("SHA-256 digest mismatch"));
    }

    #[test]
    fn rbx_rejects_parent_traversal_entry() {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zip.start_file("../evil.txt", opts).unwrap();
            zip.write_all(b"nope").unwrap();
            zip.finish().unwrap();
        }
        let err = extract_place_from_rbx(Cursor::new(cursor.into_inner()), Path::new("evil.rbx"))
            .unwrap_err();
        assert!(err.message.contains("prohibited relative segment"));
    }
}
