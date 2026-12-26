use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

fn is_windows_reserved_stem(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "CONIN$"
            | "CONOUT$"
            | "CLOCK$"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Sanitizes a filename for Windows NTFS/FAT filesystems.
///
/// Guarantees all 5 invariants proven in `TdmFormal.Security`:
/// non-empty, length `<= 180`, no forbidden/control chars, no trailing `.`/`' '`,
/// and never a Windows reserved device name (re-checked even after truncation).
pub fn sanitize_filename(raw: &str) -> String {
    const MAX_FILENAME_CHARS: usize = 180;

    let mut cleaned: String = raw
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 0x20 => '_',
            _ => c,
        })
        .collect();

    cleaned = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    if cleaned.is_empty() {
        return "download.bin".to_string();
    }

    // Reserve 1 char budget when truncating so a post-truncation `_` prefix never exceeds MAX_FILENAME_CHARS.
    let mut result = cleaned;
    if result.chars().count() > MAX_FILENAME_CHARS - 1 {
        let p = Path::new(&result);
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty() && e.chars().count() <= 16)
            .map(|e| e.trim_end_matches(['.', ' ']).to_string())
            .filter(|e| !e.is_empty());
        let stem_str = p
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&result);
        let max_len = MAX_FILENAME_CHARS - 1;
        let keep = match &ext {
            Some(e) => max_len.saturating_sub(e.chars().count() + 1),
            None => max_len,
        };
        let trunc: String = stem_str.chars().take(keep.max(1)).collect();
        let trunc = trunc.trim().trim_end_matches(['.', ' ']);
        result = match (trunc.is_empty(), ext) {
            (true, Some(e)) => format!("download.{e}"),
            (true, None) => "download.bin".to_string(),
            (false, Some(e)) => format!("{trunc}.{e}"),
            (false, None) => trunc.to_string(),
        };
    }

    result = result.trim().trim_end_matches(['.', ' ']).to_string();
    if result.is_empty() {
        return "download.bin".to_string();
    }
    if is_windows_reserved_stem(&result) {
        if result.chars().count() >= MAX_FILENAME_CHARS {
            let trimmed: String = result.chars().take(MAX_FILENAME_CHARS - 1).collect();
            result = trimmed.trim_end_matches(['.', ' ']).to_string();
        }
        result = format!("_{result}");
    }
    result
}

/// Appends `suffix` to `output_path` without replacing its original extension.
pub fn suffixed_part_path(output_path: &Path, suffix: &str) -> PathBuf {
    let mut os = output_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Returns `<dir>/<sanitized_filename>.tdm.part`.
pub fn part_path_for(output_path: &Path) -> PathBuf {
    suffixed_part_path(output_path, ".tdm.part")
}

fn path_has_disk_collision(candidate: &Path) -> bool {
    candidate.exists()
        || part_path_for(candidate).exists()
        || suffixed_part_path(candidate, ".video.tdm.part").exists()
        || suffixed_part_path(candidate, ".audio.tdm.part").exists()
}

pub fn normalize_path_key(path: &Path) -> String {
    let s = path.to_string_lossy();
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s.into_owned()
    }
}

/// Resolves a unique non-colliding path if `target` already exists on disk or in `reserved_keys`.
pub fn resolve_output_path_excluding(
    dir: &Path,
    filename: &str,
    reserved_keys: &std::collections::HashSet<String>,
) -> PathBuf {
    let safe = sanitize_filename(filename);
    let candidate = dir.join(&safe);
    if !path_has_disk_collision(&candidate)
        && !reserved_keys.contains(&normalize_path_key(&candidate))
    {
        return candidate;
    }

    let path_ref = Path::new(&safe);
    let stem = path_ref
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let ext = path_ref.extension().and_then(|s| s.to_str());

    for n in 1..10_000 {
        let numbered = match ext {
            Some(e) => format!("{stem} ({n}).{e}"),
            None => format!("{stem} ({n})"),
        };
        let p = dir.join(numbered);
        if !path_has_disk_collision(&p) && !reserved_keys.contains(&normalize_path_key(&p)) {
            return p;
        }
    }
    dir.join(format!("{stem}-{}.bin", std::process::id()))
}

/// Resolves a unique non-colliding path if `target` already exists (`file (1).ext`, etc.).
pub fn resolve_output_path(dir: &Path, filename: &str) -> PathBuf {
    resolve_output_path_excluding(dir, filename, &std::collections::HashSet::new())
}

/// Enables NTFS sparse mode on Windows to prevent multi-gigabyte synchronous zero-filling stalls.
#[cfg(windows)]
pub fn enable_ntfs_sparse_file(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::FSCTL_SET_SPARSE;

    let handle = HANDLE(file.as_raw_handle());
    let mut bytes_returned = 0u32;
    // SAFETY: `handle` is an open Win32 file handle owned by `file` for the duration of the call,
    // and `bytes_returned` points to valid mutable stack storage.
    let res = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_SPARSE,
            None,
            0,
            None,
            0,
            Some(&mut bytes_returned),
            None,
        )
    };
    if let Err(err) = res {
        let os_err = io::Error::from_raw_os_error(err.code().0);
        // Non-NTFS filesystems (e.g. exFAT/FAT32) return invalid function/not supported; degrade gracefully.
        tracing::debug!("FSCTL_SET_SPARSE unsupported or skipped: {os_err}");
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn enable_ntfs_sparse_file(_file: &File) -> io::Result<()> {
    Ok(())
}

/// Opens or creates the `.tdm.part` staging file and marks it sparse when `total_size` is known.
pub fn prepare_part_file(part_path: &Path, total_size: Option<u64>, resume: bool) -> io::Result<()> {
    if let Some(parent) = part_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let file = if resume && part_path.exists() {
        OpenOptions::new().read(true).write(true).open(part_path)?
    } else {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(part_path)?
    };

    if let Some(len) = total_size {
        enable_ntfs_sparse_file(&file)?;
        if file.metadata()?.len() != len {
            file.set_len(len)?;
        }
    }
    Ok(())
}

/// Opens an independent write handle so each worker avoids Windows synchronous File-object locking.
pub fn open_worker_writer(part_path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).open(part_path)
}

/// Writes an entire buffer at `offset` without mutating a shared cursor.
pub fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    #[cfg(windows)]
    use std::os::windows::fs::FileExt;
    #[cfg(unix)]
    use std::os::unix::fs::FileExt;

    while !buf.is_empty() {
        #[cfg(windows)]
        let written = file.seek_write(buf, offset)?;
        #[cfg(unix)]
        let written = file.write_at(buf, offset)?;

        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "failed to write whole buffer at offset",
            ));
        }
        buf = &buf[written..];
        offset += written as u64;
    }
    Ok(())
}

/// Flushes and atomically renames `<target>.tdm.part` to `<target>`, retrying briefly on transient Windows locks.
pub fn finalize_part_file(part_path: &Path, final_path: &Path, exact_size: Option<u64>) -> io::Result<()> {
    {
        let file = OpenOptions::new().write(true).open(part_path)?;
        if let Some(size) = exact_size {
            file.set_len(size)?;
        }
        file.sync_data()?;
    }

    let mut last_err = None;
    for attempt in 0..6u64 {
        match atomic_replace_file(part_path, final_path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(30 * (attempt + 1)));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("finalize_part_file failed")))
}

#[cfg(windows)]
fn atomic_replace_file(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    use windows::core::PCWSTR;

    let src_w: Vec<u16> = src
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dst_w: Vec<u16> = dst
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: both buffers are valid NUL-terminated UTF-16 strings for the call duration.
    unsafe {
        MoveFileExW(
            PCWSTR(src_w.as_ptr()),
            PCWSTR(dst_w.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| io::Error::from_raw_os_error(e.code().0))
}

#[cfg(not(windows))]
fn atomic_replace_file(src: &Path, dst: &Path) -> io::Result<()> {
    std::fs::rename(src, dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_filename_enforces_reserved_and_nonempty_after_truncation() {
        // Truncating `"CON" + 178 spaces + "x.mp4"` previously exposed `"CON.mp4"`.
        let tricky = format!("CON{}x.mp4", " ".repeat(178));
        let safe = sanitize_filename(&tricky);
        assert!(safe.chars().count() <= 180);
        assert!(!is_windows_reserved_stem(&safe));
        assert!(safe.starts_with('_'));

        // All-dots stem before extension must never become empty or `.mp4`.
        let dots = format!("{}.mp4", ".".repeat(190));
        let safe_dots = sanitize_filename(&dots);
        assert_eq!(safe_dots, "download.mp4");

        let only_dots = ".".repeat(200);
        assert_eq!(sanitize_filename(&only_dots), "download.bin");
    }

    #[test]
    fn resolve_output_path_excluding_avoids_reserved_and_split_dash_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let mut reserved = std::collections::HashSet::new();
        let p1 = resolve_output_path_excluding(dir.path(), "movie.mp4", &reserved);
        assert_eq!(p1, dir.path().join("movie.mp4"));
        reserved.insert(normalize_path_key(&p1));

        let p2 = resolve_output_path_excluding(dir.path(), "movie.mp4", &reserved);
        assert_eq!(p2, dir.path().join("movie (1).mp4"));
    }
}
