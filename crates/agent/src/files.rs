//! Files inside the user's home folder: list, read (download), write (upload).
//!
//! Every path from a phone is resolved (following symlinks) and must stay inside the home
//! folder, so `..` or links can't reach elsewhere. Uploads never overwrite: a clash gets " (1)".

use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use wsm_protocol::health::MAX_TAIL_BYTES;
use wsm_protocol::{DirListing, FileData, FileEntry, FileTail, FolderSize, FolderSizes, MAX_FILE_BYTES};

fn home() -> Result<PathBuf, String> {
    let home = directories::BaseDirs::new().ok_or("no home folder")?.home_dir().to_path_buf();
    home.canonicalize().map_err(|e| format!("can't open the home folder: {e}"))
}

/// Resolve a phone-supplied path (relative to home) to a real path inside home.
fn resolve_in(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.trim().trim_start_matches(['/', '\\']);
    let joined = if rel.is_empty() { root.to_path_buf() } else { root.join(rel) };
    let real = joined.canonicalize().map_err(|_| "that file or folder doesn't exist".to_string())?;
    if !real.starts_with(root) {
        return Err("only files inside your home folder can be reached".into());
    }
    Ok(real)
}

/// The path as the phone sees it: relative to home, `/`-separated.
fn display(root: &Path, real: &Path) -> String {
    real.strip_prefix(root)
        .map(|p| p.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"))
        .unwrap_or_default()
}

fn modified_ms(meta: &std::fs::Metadata) -> Option<u64> {
    meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_millis() as u64)
}

pub fn list(rel: &str) -> Result<DirListing, String> {
    list_in(&home()?, rel)
}

fn list_in(root: &Path, rel: &str) -> Result<DirListing, String> {
    let dir = resolve_in(root, rel)?;
    if !dir.is_dir() {
        return Err("that's a file, not a folder".into());
    }
    let mut entries: Vec<FileEntry> = std::fs::read_dir(&dir)
        .map_err(|e| format!("can't open that folder: {e}"))?
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            Some(FileEntry {
                name: e.file_name().to_string_lossy().into_owned(),
                is_dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                modified_ms: modified_ms(&meta),
            })
        })
        .collect();
    // Folders first, then by name; hidden (dot) entries last.
    entries.sort_by_key(|e| (!e.is_dir, e.name.starts_with('.'), e.name.to_lowercase()));
    Ok(DirListing { path: display(root, &dir), entries })
}

pub fn read(rel: &str) -> Result<FileData, String> {
    read_in(&home()?, rel)
}

fn read_in(root: &Path, rel: &str) -> Result<FileData, String> {
    let file = resolve_in(root, rel)?;
    let meta = std::fs::metadata(&file).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("that's a folder, not a file".into());
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!("that file is too big to send (limit {} MB)", MAX_FILE_BYTES / (1024 * 1024)));
    }
    let bytes = std::fs::read(&file).map_err(|e| format!("can't read that file: {e}"))?;
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    Ok(FileData { name, data_base64: STANDARD.encode(bytes) })
}

/// A file name the phone sent: no folders, no tricks.
fn safe_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    let bad = name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > 200
        || name.chars().any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control());
    if bad { Err("that file name isn't allowed".into()) } else { Ok(name.to_string()) }
}

/// Save an upload into `dir` (relative to home). Returns the name it was saved as.
pub fn write(dir: &str, name: &str, data_base64: &str) -> Result<String, String> {
    write_in(&home()?, dir, name, data_base64)
}

fn write_in(root: &Path, dir: &str, name: &str, data_base64: &str) -> Result<String, String> {
    let dir = resolve_in(root, dir)?;
    if !dir.is_dir() {
        return Err("uploads go into a folder".into());
    }
    let name = safe_name(name)?;
    let bytes = STANDARD.decode(data_base64).map_err(|_| "the upload was corrupted".to_string())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("that file is too big".into());
    }
    // Never overwrite: "photo.jpg" → "photo (1).jpg".
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name.as_str(), ""),
    };
    for n in 0..1000 {
        let candidate = if n == 0 { name.clone() } else { format!("{stem} ({n}){ext}") };
        let path = dir.join(&candidate);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                use std::io::Write;
                f.write_all(&bytes).map_err(|e| format!("couldn't save: {e}"))?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("couldn't save: {e}")),
        }
    }
    Err("too many files with that name".into())
}

pub fn get_clipboard() -> Result<Option<String>, String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("no clipboard: {e}"))?;
    match cb.get_text() {
        Ok(t) => Ok(Some(t)),
        Err(arboard::Error::ContentNotAvailable) => Ok(None),
        Err(e) => Err(format!("couldn't read the clipboard: {e}")),
    }
}

pub fn set_clipboard(text: &str) -> Result<(), String> {
    if text.len() > 1024 * 1024 {
        return Err("that text is too long for the clipboard".into());
    }
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("no clipboard: {e}"))?;
    cb.set_text(text.to_string()).map_err(|e| format!("couldn't set the clipboard: {e}"))
}

/// The end of a text file (or what was added after `from`), for following a log.
pub fn tail(rel: &str, from: Option<u64>) -> Result<FileTail, String> {
    tail_in(&home()?, rel, from)
}

fn tail_in(root: &Path, rel: &str, from: Option<u64>) -> Result<FileTail, String> {
    use std::io::{Read, Seek, SeekFrom};
    let path = resolve_in(root, rel)?;
    let mut file = std::fs::File::open(&path).map_err(|e| format!("can't open that file: {e}"))?;
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    if !path.is_file() {
        return Err("that's a folder, not a file".into());
    }
    // Shrunk (rotated or truncated): start again from the end of the new file.
    let reset = from.is_some_and(|f| f > size);
    let start = match from {
        Some(f) if f <= size => f.max(size.saturating_sub(MAX_TAIL_BYTES)),
        _ => size.saturating_sub(MAX_TAIL_BYTES),
    };
    file.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(MAX_TAIL_BYTES).read_to_end(&mut bytes).map_err(|e| format!("can't read that file: {e}"))?;
    if bytes.contains(&0) {
        return Err("that doesn't look like a text file".into());
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    // A fresh look starts at a line, not halfway through one.
    if (from.is_none() || reset) && start > 0
        && let Some(nl) = text.find('\n')
    {
        text.drain(..=nl);
    }
    Ok(FileTail { path: display(root, &path), offset: start + bytes.len() as u64, size, text, reset })
}

/// Stop adding up a folder after this many entries or this long; sizes are then "at least".
const SIZES_MAX_ENTRIES: u64 = 300_000;
const SIZES_MAX_TIME: std::time::Duration = std::time::Duration::from_secs(25);

/// How much space each thing in a folder takes, biggest first. Links aren't followed.
pub fn sizes(rel: &str) -> Result<FolderSizes, String> {
    sizes_in(&home()?, rel)
}

fn sizes_in(root: &Path, rel: &str) -> Result<FolderSizes, String> {
    let dir = resolve_in(root, rel)?;
    if !dir.is_dir() {
        return Err("that's a file, not a folder".into());
    }
    let started = std::time::Instant::now();
    let mut seen = 0u64;
    let mut partial = false;
    let mut entries: Vec<FolderSize> = std::fs::read_dir(&dir)
        .map_err(|e| format!("can't open that folder: {e}"))?
        .flatten()
        .filter_map(|e| {
            let meta = e.path().symlink_metadata().ok()?;
            let bytes = if meta.is_dir() { dir_size(&e.path(), &mut seen, &mut partial, started) } else { meta.len() };
            Some(FolderSize { name: e.file_name().to_string_lossy().into_owned(), is_dir: meta.is_dir(), bytes })
        })
        .collect();
    entries.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    let total_bytes = entries.iter().map(|e| e.bytes).sum();
    entries.truncate(200);
    Ok(FolderSizes { path: display(root, &dir), entries, total_bytes, partial })
}

fn dir_size(dir: &Path, seen: &mut u64, partial: &mut bool, started: std::time::Instant) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&d) else { continue };
        for e in read.flatten() {
            *seen += 1;
            if *seen > SIZES_MAX_ENTRIES || started.elapsed() > SIZES_MAX_TIME {
                *partial = true;
                return total;
            }
            let Ok(meta) = e.path().symlink_metadata() else { continue };
            if meta.is_dir() {
                stack.push(e.path());
            } else {
                total += meta.len();
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox() -> PathBuf {
        // Unique per test: tests run in parallel and each deletes its folder at the end.
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("wsm-files-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs/note.txt"), b"hello").unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn lists_reads_and_stays_inside() {
        let root = sandbox();
        let listing = list_in(&root, "").unwrap();
        assert_eq!(listing.path, "");
        assert!(listing.entries.iter().any(|e| e.name == "docs" && e.is_dir));
        assert_eq!(list_in(&root, "/docs").unwrap().path, "docs");

        let file = read_in(&root, "docs/note.txt").unwrap();
        assert_eq!(STANDARD.decode(file.data_base64).unwrap(), b"hello");

        assert!(list_in(&root, "..").is_err(), "parent of home refused");
        assert!(read_in(&root, "docs/../../outside.txt").is_err());
        assert!(list_in(&root, "docs/note.txt").is_err(), "file isn't a folder");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn uploads_never_overwrite_and_reject_bad_names() {
        let root = sandbox();
        let data = STANDARD.encode(b"x");
        assert_eq!(write_in(&root, "docs", "note.txt", &data).unwrap(), "note (1).txt");
        assert_eq!(write_in(&root, "docs", "note.txt", &data).unwrap(), "note (2).txt");
        assert_eq!(std::fs::read(root.join("docs/note.txt")).unwrap(), b"hello", "original untouched");
        assert!(write_in(&root, "docs", "../evil.txt", &data).is_err());
        assert!(write_in(&root, "docs", "..", &data).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn tails_follow_a_growing_file_and_notice_rotation() {
        let root = sandbox();
        let log = root.join("docs/app.log");
        std::fs::write(&log, "one\ntwo\n").unwrap();
        let first = tail_in(&root, "docs/app.log", None).unwrap();
        assert_eq!((first.text.as_str(), first.offset, first.reset), ("one\ntwo\n", 8, false));
        assert_eq!(first.path, "docs/app.log");
        std::fs::write(&log, "one\ntwo\nthree\n").unwrap();
        let more = tail_in(&root, "docs/app.log", Some(first.offset)).unwrap();
        assert_eq!(more.text, "three\n");
        std::fs::write(&log, "new\n").unwrap();
        let rotated = tail_in(&root, "docs/app.log", Some(more.offset)).unwrap();
        assert!(rotated.reset);
        assert_eq!(rotated.text, "new\n");
        assert!(tail_in(&root, "docs", None).is_err(), "folders can't be tailed");
        assert!(tail_in(&root, "../x.log", None).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sizes_add_up_folders_biggest_first() {
        let root = sandbox();
        std::fs::create_dir_all(root.join("big/inner")).unwrap();
        std::fs::write(root.join("big/inner/a.bin"), vec![0u8; 3000]).unwrap();
        std::fs::write(root.join("small.txt"), vec![0u8; 10]).unwrap();
        let s = sizes_in(&root, "").unwrap();
        assert_eq!(s.entries[0].name, "big");
        assert_eq!(s.entries[0].bytes, 3000);
        assert!(s.entries.iter().any(|e| e.name == "small.txt" && e.bytes == 10 && !e.is_dir));
        assert_eq!(s.total_bytes, 3000 + 10 + 5);
        assert!(!s.partial);
        let _ = std::fs::remove_dir_all(&root);
    }
}
