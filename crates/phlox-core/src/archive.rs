//! Safe archive extraction for Phlox runtimes (`.tar.gz`, `.tar.xz`, `.zip`, and standalone files).

use std::fs::{self, File};
use std::io::{self, BufReader, Cursor, Read};
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use thiserror::Error;

use crate::catalog::ArchiveFormat;

/// Errors returned while extracting a downloaded runtime archive.
#[derive(Debug, Error)]
pub enum ArchiveError {
    /// I/O failure while reading the archive or writing extracted files.
    #[error("archive I/O error at {path}: {source}")]
    Io {
        /// Path associated with the failed I/O operation.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },

    /// Decompressing an `.xz` stream failed.
    #[error("failed to decompress xz archive {path}: {message}")]
    XzDecompress {
        /// Archive path that failed decompression.
        path: PathBuf,
        /// Decoder error description.
        message: String,
    },

    /// Parsing or extracting a `.zip` archive failed.
    #[error("failed to extract zip archive {path}: {source}")]
    Zip {
        /// Archive path that failed extraction.
        path: PathBuf,
        /// Underlying zip error.
        #[source]
        source: zip::result::ZipError,
    },

    /// An archive entry attempted to write outside the extraction root (path traversal).
    #[error("unsafe archive entry path rejected: {entry_path}")]
    UnsafeEntryPath {
        /// Offending archive entry path.
        entry_path: String,
    },

    /// A symlink entry attempted to point outside the extraction root.
    #[error("unsafe symlink target rejected for {entry_path} -> {target}")]
    UnsafeSymlinkTarget {
        /// Archive entry path of the symlink.
        entry_path: String,
        /// Target path declared by the symlink.
        target: String,
    },
}

/// Extracts `archive_path` into `dest_dir` according to `format` and `strip_components`.
///
/// All extracted paths are validated to stay inside `dest_dir`, and Unix file mode bits
/// (such as executable permissions) are preserved.
///
/// # Errors
///
/// Returns an [`ArchiveError`] if decompression, extraction, or path-safety validation fails.
pub fn extract_archive(
    archive_path: &Path,
    dest_dir: &Path,
    format: ArchiveFormat,
    strip_components: usize,
) -> Result<(), ArchiveError> {
    fs::create_dir_all(dest_dir).map_err(|source| ArchiveError::Io {
        path: dest_dir.to_path_buf(),
        source,
    })?;

    match format {
        ArchiveFormat::TarGz => extract_tar_gz(archive_path, dest_dir, strip_components),
        ArchiveFormat::TarXz => extract_tar_xz(archive_path, dest_dir, strip_components),
        ArchiveFormat::Zip => extract_zip(archive_path, dest_dir, strip_components),
        ArchiveFormat::Phar | ArchiveFormat::RawFile => {
            copy_standalone_file(archive_path, dest_dir)
        }
    }
}

/// Extracts a `.tar.gz` archive into `dest_dir`.
fn extract_tar_gz(
    archive_path: &Path,
    dest_dir: &Path,
    strip_components: usize,
) -> Result<(), ArchiveError> {
    let file = File::open(archive_path).map_err(|source| ArchiveError::Io {
        path: archive_path.to_path_buf(),
        source,
    })?;

    let decoder = GzDecoder::new(BufReader::new(file));

    extract_tar_reader(decoder, archive_path, dest_dir, strip_components)
}

/// Extracts a `.tar.xz` archive into `dest_dir` using pure-Rust XZ decompression.
fn extract_tar_xz(
    archive_path: &Path,
    dest_dir: &Path,
    strip_components: usize,
) -> Result<(), ArchiveError> {
    let file = File::open(archive_path).map_err(|source| ArchiveError::Io {
        path: archive_path.to_path_buf(),
        source,
    })?;

    let mut reader = BufReader::new(file);
    let mut decompressed = Vec::new();

    lzma_rs::xz_decompress(&mut reader, &mut decompressed).map_err(|err| {
        ArchiveError::XzDecompress {
            path: archive_path.to_path_buf(),
            message: err.to_string(),
        }
    })?;

    extract_tar_reader(
        Cursor::new(decompressed),
        archive_path,
        dest_dir,
        strip_components,
    )
}

/// Extracts entries from a tar stream while enforcing path-traversal and symlink safety.
fn extract_tar_reader<R: Read>(
    reader: R,
    archive_path: &Path,
    dest_dir: &Path,
    strip_components: usize,
) -> Result<(), ArchiveError> {
    let mut archive = tar::Archive::new(reader);
    let entries = archive.entries().map_err(|source| ArchiveError::Io {
        path: archive_path.to_path_buf(),
        source,
    })?;

    for entry_result in entries {
        let mut entry = entry_result.map_err(|source| ArchiveError::Io {
            path: archive_path.to_path_buf(),
            source,
        })?;

        let raw_path = entry
            .path()
            .map_err(|source| ArchiveError::Io {
                path: archive_path.to_path_buf(),
                source,
            })?
            .into_owned();

        let Some(relative_path) = sanitize_and_strip_path(&raw_path, strip_components)? else {
            continue;
        };

        let target_path = dest_dir.join(&relative_path);
        let entry_type = entry.header().entry_type();

        if entry_type.is_dir() {
            fs::create_dir_all(&target_path).map_err(|source| ArchiveError::Io {
                path: target_path,
                source,
            })?;
            continue;
        }

        if entry_type.is_symlink() {
            extract_tar_symlink(&entry, &relative_path, &target_path, dest_dir)?;
            continue;
        }

        if entry_type.is_hard_link() {
            let link_name = entry
                .link_name()
                .map_err(|source| ArchiveError::Io {
                    path: archive_path.to_path_buf(),
                    source,
                })?
                .ok_or_else(|| ArchiveError::UnsafeEntryPath {
                    entry_path: raw_path.display().to_string(),
                })?;

            let Some(link_rel) = sanitize_and_strip_path(&link_name, strip_components)? else {
                return Err(ArchiveError::UnsafeEntryPath {
                    entry_path: link_name.display().to_string(),
                });
            };

            let link_target = dest_dir.join(link_rel);
            ensure_parent_exists(&target_path)?;
            remove_if_exists(&target_path)?;

            fs::hard_link(&link_target, &target_path).map_err(|source| ArchiveError::Io {
                path: target_path,
                source,
            })?;
            continue;
        }

        if entry_type.is_file() {
            let mode = entry.header().mode().ok();
            ensure_parent_exists(&target_path)?;
            remove_if_exists(&target_path)?;

            let mut out_file = File::create(&target_path).map_err(|source| ArchiveError::Io {
                path: target_path.clone(),
                source,
            })?;

            io::copy(&mut entry, &mut out_file).map_err(|source| ArchiveError::Io {
                path: target_path.clone(),
                source,
            })?;

            if let Some(unix_mode) = mode {
                apply_unix_permissions(&target_path, unix_mode)?;
            }
        }
    }

    Ok(())
}

/// Extracts a symlink entry from a tar archive after verifying its target stays inside `dest_dir`.
fn extract_tar_symlink<R: Read>(
    entry: &tar::Entry<'_, R>,
    relative_path: &Path,
    target_path: &Path,
    dest_dir: &Path,
) -> Result<(), ArchiveError> {
    let link_name = entry
        .link_name()
        .map_err(|source| ArchiveError::Io {
            path: target_path.to_path_buf(),
            source,
        })?
        .ok_or_else(|| ArchiveError::UnsafeEntryPath {
            entry_path: relative_path.display().to_string(),
        })?;

    validate_symlink_stays_within_root(relative_path, &link_name, dest_dir)?;
    ensure_parent_exists(target_path)?;
    remove_if_exists(target_path)?;

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&link_name, target_path).map_err(|source| ArchiveError::Io {
            path: target_path.to_path_buf(),
            source,
        })?;
    }

    #[cfg(not(unix))]
    {
        let _ = (&link_name, target_path);
    }

    Ok(())
}

/// Extracts a `.zip` archive into `dest_dir` while enforcing path-traversal safety.
fn extract_zip(
    archive_path: &Path,
    dest_dir: &Path,
    strip_components: usize,
) -> Result<(), ArchiveError> {
    let file = File::open(archive_path).map_err(|source| ArchiveError::Io {
        path: archive_path.to_path_buf(),
        source,
    })?;

    let mut archive = zip::ZipArchive::new(file).map_err(|source| ArchiveError::Zip {
        path: archive_path.to_path_buf(),
        source,
    })?;

    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|source| ArchiveError::Zip {
                path: archive_path.to_path_buf(),
                source,
            })?;

        let raw_name = entry.name().to_string();
        let raw_path = Path::new(&raw_name);

        let Some(relative_path) = sanitize_and_strip_path(raw_path, strip_components)? else {
            continue;
        };

        let target_path = dest_dir.join(&relative_path);

        if entry.is_dir() {
            fs::create_dir_all(&target_path).map_err(|source| ArchiveError::Io {
                path: target_path,
                source,
            })?;
            continue;
        }

        ensure_parent_exists(&target_path)?;
        remove_if_exists(&target_path)?;

        let mut out_file = File::create(&target_path).map_err(|source| ArchiveError::Io {
            path: target_path.clone(),
            source,
        })?;

        io::copy(&mut entry, &mut out_file).map_err(|source| ArchiveError::Io {
            path: target_path.clone(),
            source,
        })?;

        if let Some(unix_mode) = entry.unix_mode() {
            apply_unix_permissions(&target_path, unix_mode)?;
        }
    }

    Ok(())
}

/// Copies a standalone downloaded file (e.g. `.phar` or `.php`) into `dest_dir`.
fn copy_standalone_file(archive_path: &Path, dest_dir: &Path) -> Result<(), ArchiveError> {
    let file_name = archive_path
        .file_name()
        .ok_or_else(|| ArchiveError::UnsafeEntryPath {
            entry_path: archive_path.display().to_string(),
        })?;

    let target_path = dest_dir.join(file_name);

    fs::copy(archive_path, &target_path).map_err(|source| ArchiveError::Io {
        path: target_path,
        source,
    })?;

    Ok(())
}

/// Strips `strip_components` leading normal components and rejects path-traversal components.
///
/// Returns `Ok(None)` if stripping removes every component (e.g., the top-level directory entry).
fn sanitize_and_strip_path(
    raw_path: &Path,
    strip_components: usize,
) -> Result<Option<PathBuf>, ArchiveError> {
    let mut normal_components = Vec::new();

    for component in raw_path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => normal_components.push(part),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ArchiveError::UnsafeEntryPath {
                    entry_path: raw_path.display().to_string(),
                });
            }
        }
    }

    if normal_components.len() <= strip_components {
        return Ok(None);
    }

    let mut clean = PathBuf::new();

    for part in normal_components.into_iter().skip(strip_components) {
        clean.push(part);
    }

    Ok(Some(clean))
}

/// Validates that a symlink at `relative_path` pointing to `link_target` resolves within `dest_dir`.
fn validate_symlink_stays_within_root(
    relative_path: &Path,
    link_target: &Path,
    _dest_dir: &Path,
) -> Result<(), ArchiveError> {
    if link_target.is_absolute() {
        return Err(ArchiveError::UnsafeSymlinkTarget {
            entry_path: relative_path.display().to_string(),
            target: link_target.display().to_string(),
        });
    }

    let mut depth: isize = relative_path
        .parent()
        .map(|parent| parent.components().count() as isize)
        .unwrap_or(0);

    for component in link_target.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(_) => depth += 1,
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return Err(ArchiveError::UnsafeSymlinkTarget {
                        entry_path: relative_path.display().to_string(),
                        target: link_target.display().to_string(),
                    });
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(ArchiveError::UnsafeSymlinkTarget {
                    entry_path: relative_path.display().to_string(),
                    target: link_target.display().to_string(),
                });
            }
        }
    }

    Ok(())
}

/// Ensures the parent directory of `path` exists.
fn ensure_parent_exists(path: &Path) -> Result<(), ArchiveError> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };

    fs::create_dir_all(parent).map_err(|source| ArchiveError::Io {
        path: parent.to_path_buf(),
        source,
    })
}

/// Removes an existing file or symlink at `path` before replacing it during extraction.
fn remove_if_exists(path: &Path) -> Result<(), ArchiveError> {
    if path.symlink_metadata().is_ok() {
        fs::remove_file(path).map_err(|source| ArchiveError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }

    Ok(())
}

/// Applies Unix permission bits to `path` (no-op on non-Unix platforms).
fn apply_unix_permissions(path: &Path, mode: u32) -> Result<(), ArchiveError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let sanitized_mode = mode & 0o777;

        if sanitized_mode != 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(sanitized_mode)).map_err(
                |source| ArchiveError::Io {
                    path: path.to_path_buf(),
                    source,
                },
            )?;
        }
    }

    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    use flate2::write::GzEncoder;
    use flate2::Compression;

    use super::*;

    static ARCHIVE_TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// Creates a unique temporary directory for an archive unit test.
    fn temp_dir(label: &str) -> PathBuf {
        let id = ARCHIVE_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "phlox-archive-test-{}-{}-{label}",
            std::process::id(),
            id
        ));

        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// Builds a tar byte buffer containing `(path, contents, mode)` file entries.
    fn build_tar_bytes(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());

        for (path, data, mode) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(*mode);
            header.set_cksum();

            builder
                .append_data(&mut header, path, *data)
                .expect("append tar entry");
        }

        builder.into_inner().expect("finish tar")
    }

    #[test]
    fn extracts_tar_gz_with_strip_components_and_executable_mode() {
        let root = temp_dir("targz");
        let archive_path = root.join("sample.tar.gz");
        let dest = root.join("out");

        let tar_bytes = build_tar_bytes(&[("topdir/bin/tool", b"#!/bin/sh\necho ok\n", 0o755)]);
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar_bytes).expect("gzip write");
        fs::write(&archive_path, encoder.finish().expect("gzip finish")).expect("write archive");

        extract_archive(&archive_path, &dest, ArchiveFormat::TarGz, 1).expect("extract tar.gz");

        let extracted = dest.join("bin/tool");
        assert!(extracted.is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&extracted).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn extracts_tar_xz_archive() {
        let root = temp_dir("tarxz");
        let archive_path = root.join("sample.tar.xz");
        let dest = root.join("out");

        let tar_bytes = build_tar_bytes(&[("pkg/bin/mysqld", b"fake-mysqld", 0o755)]);
        let mut xz_bytes = Vec::new();
        lzma_rs::xz_compress(&mut Cursor::new(&tar_bytes), &mut xz_bytes).expect("xz compress");
        fs::write(&archive_path, xz_bytes).expect("write tar.xz");

        extract_archive(&archive_path, &dest, ArchiveFormat::TarXz, 1).expect("extract tar.xz");

        assert_eq!(
            fs::read(dest.join("bin/mysqld")).expect("read extracted"),
            b"fake-mysqld"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn extracts_zip_archive_with_strip_components() {
        let root = temp_dir("zip");
        let archive_path = root.join("sample.zip");
        let dest = root.join("out");

        let zip_file = File::create(&archive_path).expect("create zip");
        let mut writer = zip::ZipWriter::new(zip_file);
        let options = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
        writer
            .start_file("wrapper/caddy", options)
            .expect("start zip entry");
        writer.write_all(b"fake-caddy").expect("write zip entry");
        writer.finish().expect("finish zip");

        extract_archive(&archive_path, &dest, ArchiveFormat::Zip, 1).expect("extract zip");

        assert_eq!(
            fs::read(dest.join("caddy")).expect("read extracted"),
            b"fake-caddy"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_path_traversal_entries() {
        assert!(sanitize_and_strip_path(Path::new("../escape"), 0).is_err());
        assert!(sanitize_and_strip_path(Path::new("/etc/passwd"), 0).is_err());
        assert!(sanitize_and_strip_path(Path::new("a/../../escape"), 0).is_err());
    }
}
