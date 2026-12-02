//! The one way seatswap writes a file, and the one module that knows about file
//! modes and how to make private files and folders. `append_line` is also the
//! one way seatswap appends a line to a file.
//!
//! A write goes to a temp file in the same folder, is fsynced, renamed over the
//! target, and (Unix) the folder is fsynced. When `path` is a symbolic link the
//! write goes through it: the temp file is made beside the file the link finally
//! points to, that file keeps its mode, and the link stays a link. A link whose
//! target does not exist is an error naming the link and no file is created. On
//! Unix an existing file keeps its mode and a new one gets the mode of
//! `access_if_new`; on Windows a file gets the permissions of its folder, and the
//! rename is retried briefly while another program holds the target open. An
//! append is one write of every line and its newline, then fsynced; a new file
//! gets the mode of `access_if_new`, an existing one keeps its mode.
//!
//! A writer that is killed between making its temp file and the rename (Claude
//! Code stops a status line command that is still running) cannot clean up; the
//! next successful write of the same file removes that file's temp files older
//! than [`STALE_TEMP_AGE`], which no running write can still own.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::time::{Duration, Instant};

/// Who may read a file seatswap creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Unix: mode 0600.
    Private,
    /// Unix: mode 0644.
    Shared,
}

#[cfg(unix)]
impl Access {
    fn mode(self) -> u32 {
        match self {
            Access::Private => 0o600,
            Access::Shared => 0o644,
        }
    }
}

/// A temp file of a write this old is a killed writer's: a write takes
/// milliseconds, so no running write can still own it.
const STALE_TEMP_AGE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// How long a rename over a file another program holds open is retried (Windows).
#[cfg(windows)]
const RENAME_RETRY: Duration = Duration::from_secs(2);

/// Replace `path` with `bytes` atomically. A reader sees the old or the new
/// content, never a mix. The parent folder must exist. An existing file keeps
/// its mode (Unix); a new one is created with `access_if_new`.
///
/// A symbolic link at `path` is written through, not replaced: the temp file is
/// made beside the file the chain of links finally points to, that file keeps its
/// mode, and every link stays. A link whose target (or later link) does not
/// exist is a `NotFound` error naming that link, and no file is created beside
/// it.
pub fn write_atomic(path: &Path, bytes: &[u8], access_if_new: Access) -> io::Result<()> {
    let target = write_target(path)?;
    #[cfg(unix)]
    let dir = target
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    #[cfg(unix)]
    let mode = match fs::metadata(&target) {
        Ok(m) => m.permissions().mode() & 0o7777,
        Err(e) if e.kind() == io::ErrorKind::NotFound => access_if_new.mode(),
        Err(e) => return Err(e),
    };
    // Windows has no file modes: the new file gets its folder's permissions.
    #[cfg(windows)]
    let _ = access_if_new;
    let tmp = temp_path(&target);
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(mode);
        let mut f = options.open(&tmp)?;
        // create_new honours the umask; set the mode explicitly.
        #[cfg(unix)]
        f.set_permissions(fs::Permissions::from_mode(mode))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        #[cfg(unix)]
        {
            fs::rename(&tmp, &target)?;
            File::open(dir)?.sync_all()
        }
        // Windows refuses to open a folder as a file, so there is no folder sync.
        #[cfg(windows)]
        rename_with_retry(&tmp, &target, RENAME_RETRY)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    if result.is_ok() {
        remove_stale_temps(&target);
    }
    result
}

/// Remove the temp files of writes to `target` that a killed writer left
/// behind: the names [`temp_path`] makes for `target`, last written more than
/// [`STALE_TEMP_AGE`] ago. Cleaning is best effort after a write that
/// succeeded: a folder that cannot be listed or a file another writer removed
/// first changes nothing, and the write is not failed for it.
fn remove_stale_temps(target: &Path) {
    let (Some(dir), Some(name)) = (target.parent(), target.file_name()) else {
        return;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let prefix = format!(".{}.seatswap-tmp-", name.to_string_lossy());
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > STALE_TEMP_AGE);
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The file a write to `path` must replace: `path` when it is not a symbolic
/// link (also when it does not exist yet), or the file a chain of links at
/// `path` finally points to. A link whose target is missing is `NotFound` with
/// a text that names that link; a chain that loops is `InvalidInput`.
fn write_target(path: &Path) -> io::Result<PathBuf> {
    const MAX_LINKS: usize = 40;
    let mut current = path.to_path_buf();
    for _ in 0..=MAX_LINKS {
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(e) => return Err(e),
        };
        if !metadata.file_type().is_symlink() {
            return Ok(current);
        }
        let target = fs::read_link(&current)?;
        let next = if target.is_absolute() {
            target
        } else {
            current
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .join(target)
        };
        match fs::symlink_metadata(&next) {
            Ok(_) => current = next,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "{} is a symbolic link to {}, which does not exist",
                        current.display(),
                        next.display()
                    ),
                ))
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "{} has more than {MAX_LINKS} symbolic links in a row",
            path.display()
        ),
    ))
}

/// The longest line, with its newline, that `append_line` and `append_lines`
/// accept.
pub const MAX_LINE_BYTES: usize = 4096;

/// Append `line` plus '\n' as one write to `path`; see [`append_lines`].
pub fn append_line(path: &Path, line: &str, access_if_new: Access) -> io::Result<()> {
    append_lines(path, &[line], access_if_new)
}

/// Append every line of `lines`, each plus '\n', as one write to `path`
/// (created with `access_if_new` when missing), then fsync. No line may contain
/// '\n' and, with its newline, each must fit in `MAX_LINE_BYTES`: otherwise
/// `InvalidInput` with a text that says what is wrong. Every line is checked
/// before the file is opened, so a rejected line leaves no file and changes no
/// existing one, and a write that fails leaves none of the lines. When the file
/// is not empty and its last byte is not '\n' (a crash left a torn last line),
/// the write starts with a '\n', so the torn part stays a line of its own and
/// the new records are whole lines; that leading newline does not count toward
/// `MAX_LINE_BYTES`. An existing file keeps its mode (Unix); a new one gets the
/// mode of `access_if_new`.
pub fn append_lines<S: AsRef<str>>(
    path: &Path,
    lines: &[S],
    access_if_new: Access,
) -> io::Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let mut bytes = Vec::new();
    for line in lines {
        let line = line.as_ref();
        if line.contains('\n') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the line contains a newline",
            ));
        }
        let len = line.len() + 1;
        if len > MAX_LINE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("the line is {len} bytes with its newline, more than {MAX_LINE_BYTES}"),
            ));
        }
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
    }

    let mut options = OpenOptions::new();
    options.read(true).append(true).create_new(true);
    #[cfg(unix)]
    options.mode(access_if_new.mode());
    #[cfg(windows)]
    let _ = access_if_new;
    let (mut file, created) = match options.open(path) {
        Ok(file) => (file, true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            // The file is already there: append to it and keep its mode.
            (
                OpenOptions::new().read(true).append(true).open(path)?,
                false,
            )
        }
        Err(e) => return Err(e),
    };
    #[cfg(unix)]
    if created {
        // create_new honours the umask; set the mode explicitly.
        file.set_permissions(fs::Permissions::from_mode(access_if_new.mode()))?;
    }
    if !created {
        let end = file.seek(SeekFrom::End(0))?;
        if end > 0 {
            file.seek(SeekFrom::Start(end - 1))?;
            let mut last = [0u8; 1];
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                bytes.insert(0, b'\n');
            }
        }
    }
    file.write_all(&bytes)?;
    file.sync_all()
}

/// `fs::rename`, retried while it fails with access denied (OS error 5) or a
/// sharing violation (OS error 32): another program holds the target open
/// without delete sharing. Waits 10 ms, doubling up to 200 ms, until `budget`
/// has passed since the first attempt; then the last error is returned as it is.
/// Any other error returns at once.
#[cfg(windows)]
fn rename_with_retry(from: &Path, to: &Path, budget: Duration) -> io::Result<()> {
    const FIRST_WAIT: Duration = Duration::from_millis(10);
    const LONGEST_WAIT: Duration = Duration::from_millis(200);
    let started = Instant::now();
    let mut wait = FIRST_WAIT;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) => {
                let elapsed = started.elapsed();
                if elapsed >= budget {
                    return Err(e);
                }
                std::thread::sleep(wait.min(budget - elapsed));
                wait = (wait * 2).min(LONGEST_WAIT);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Copy `path` to `<path>.seatswap-backup` (private) unless that backup
/// already exists (spec §13). Returns whether a backup was made. A missing
/// `path` makes no backup.
pub fn backup_once(path: &Path) -> io::Result<bool> {
    let backup = {
        let mut s = path.as_os_str().to_os_string();
        s.push(".seatswap-backup");
        PathBuf::from(s)
    };
    if backup.exists() || !path.exists() {
        return Ok(false);
    }
    let bytes = fs::read(path)?;
    write_atomic(&backup, &bytes, Access::Private)?;
    Ok(true)
}

/// Make sure `dir` exists as a folder only its owner can use. A missing folder
/// is created with its parents (Unix: mode 0700, set explicitly because the
/// umask filters the requested mode). An existing folder is left exactly as it
/// is. Something else in its place is an `AlreadyExists` error.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    match fs::metadata(dir) {
        Ok(metadata) if metadata.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "exists but is not a folder",
            ))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(dir)?;
    restrict_dir(dir)
}

/// Tighten an existing folder to its owner. Unix: mode 0700. Windows: a folder
/// has its parent's permissions and there is nothing to set.
pub fn restrict_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    #[cfg(windows)]
    {
        let _ = dir;
        Ok(())
    }
}

/// Open `path` for reading and writing, creating it when missing, never
/// truncating. A file created here is private (Unix: mode 0600).
pub fn open_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path)
}

fn temp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let unique = uuid::Uuid::new_v4().simple().to_string();
    path.with_file_name(format!(
        ".{name}.seatswap-tmp-{}-{}",
        std::process::id(),
        &unique[..12]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    #[cfg(unix)]
    fn keeps_mode_of_existing_file_and_sets_new_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("f.json");
        write_atomic(&p, b"one", Access::Private).unwrap();
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&p, fs::Permissions::from_mode(0o640)).unwrap();
        write_atomic(&p, b"two", Access::Private).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o640
        );
        // no temp files left behind
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    #[cfg(unix)]
    fn shared_access_creates_mode_0644() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("seatswap.desktop");
        write_atomic(&p, b"[Desktop Entry]\n", Access::Shared).unwrap();
        assert_eq!(mode(&p), 0o644);
    }

    #[test]
    fn backup_is_made_once() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join(".credentials.json");
        assert!(!backup_once(&p).unwrap());
        fs::write(&p, b"first").unwrap();
        assert!(backup_once(&p).unwrap());
        fs::write(&p, b"second").unwrap();
        assert!(!backup_once(&p).unwrap());
        let b = tmp.path().join(".credentials.json.seatswap-backup");
        assert_eq!(fs::read(&b).unwrap(), b"first");
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&b).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn new_file_has_the_content() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("accounts.json");
        write_atomic(&p, b"{\"version\":1}", Access::Private).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"{\"version\":1}");
        assert_eq!(names_in(tmp.path()), vec!["accounts.json"]);
    }

    /// A writer killed before its rename leaves its temp file; the next write
    /// of the same file removes the old ones, keeps one a running write may
    /// still own, and leaves other files' temp files alone.
    #[test]
    fn a_write_removes_the_temp_files_of_killed_writers() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("feed.json");
        let old = filetime::FileTime::from_system_time(
            std::time::SystemTime::now() - std::time::Duration::from_secs(3600),
        );
        let killed = tmp
            .path()
            .join(".feed.json.seatswap-tmp-1131026-1b757df1055f");
        let killed_full = tmp
            .path()
            .join(".feed.json.seatswap-tmp-1131113-1fb25ce57708");
        let running = tmp
            .path()
            .join(".feed.json.seatswap-tmp-2219487-261560c4bfc9");
        let other = tmp
            .path()
            .join(".google.json.seatswap-tmp-79496-5756cc4f87ce");
        fs::write(&killed, b"").unwrap();
        fs::write(&killed_full, b"{\"at\":\"2026-11-30T23:30:00Z\"}").unwrap();
        fs::write(&running, b"").unwrap();
        fs::write(&other, b"").unwrap();
        for path in [&killed, &killed_full, &other] {
            filetime::set_file_mtime(path, old).unwrap();
        }

        write_atomic(&p, b"{}", Access::Private).unwrap();

        assert_eq!(
            names_in(tmp.path()),
            vec![
                ".feed.json.seatswap-tmp-2219487-261560c4bfc9",
                ".google.json.seatswap-tmp-79496-5756cc4f87ce",
                "feed.json",
            ]
        );
    }

    #[test]
    fn replacing_keeps_no_temp_file() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join(".credentials.json");
        fs::write(&p, b"old").unwrap();
        write_atomic(&p, b"new", Access::Private).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"new");
        assert_eq!(names_in(tmp.path()), vec![".credentials.json"]);
    }

    #[test]
    fn failed_write_leaves_no_temp_file() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("missing").join("accounts.json");
        let err = write_atomic(&p, b"{}", Access::Private).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(names_in(tmp.path()).is_empty());
    }

    #[test]
    fn ensure_private_dir_creates_nested_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("one").join("two").join("seatswap");
        ensure_private_dir(&dir).unwrap();
        assert!(dir.is_dir());
        #[cfg(unix)]
        assert_eq!(mode(&dir), 0o700);
    }

    #[test]
    fn ensure_private_dir_leaves_an_existing_folder_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("seatswap");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("accounts.json"), b"{}").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        ensure_private_dir(&dir).unwrap();
        assert_eq!(names_in(&dir), vec!["accounts.json"]);
        #[cfg(unix)]
        assert_eq!(mode(&dir), 0o755);
    }

    #[test]
    fn ensure_private_dir_rejects_a_file_in_its_place() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("seatswap");
        fs::write(&dir, b"not a folder").unwrap();
        let err = ensure_private_dir(&dir).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(err.to_string(), "exists but is not a folder");
        assert!(dir.is_file());
    }

    #[test]
    #[cfg(unix)]
    fn restrict_dir_sets_0700() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("secrets");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        restrict_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
    }

    #[test]
    fn open_private_creates_and_never_truncates() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("switch.lock");
        drop(open_private(&p).unwrap());
        assert!(p.is_file());
        #[cfg(unix)]
        assert_eq!(mode(&p), 0o600);
        fs::write(&p, b"kept").unwrap();
        drop(open_private(&p).unwrap());
        assert_eq!(fs::read(&p).unwrap(), b"kept");
    }

    #[test]
    fn append_line_creates_the_file_private() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("events.jsonl");
        append_line(&p, "a", Access::Private).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"a\n");
        #[cfg(unix)]
        assert_eq!(mode(&p), 0o600);
    }

    #[test]
    fn append_line_adds_after_existing_content() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("events.jsonl");
        fs::write(&p, b"a\n").unwrap();
        append_line(&p, "b", Access::Private).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"a\nb\n");
    }

    #[test]
    fn append_line_starts_a_new_line_after_a_torn_one() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("events.jsonl");
        // A crash while appending left half a line behind.
        fs::write(&p, b"{\"t\":\"2026-11-14T1").unwrap();
        append_line(&p, "{\"t\":\"2026-11-15T10:00:00Z\"}", Access::Private).unwrap();
        assert_eq!(
            fs::read(&p).unwrap(),
            b"{\"t\":\"2026-11-14T1\n{\"t\":\"2026-11-15T10:00:00Z\"}\n"
        );
    }

    #[test]
    fn append_lines_writes_every_line_at_once() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("tokens.jsonl");
        fs::write(&p, b"a\n").unwrap();
        let lines = vec!["b".to_string(), "c".to_string()];
        append_lines(&p, &lines, Access::Private).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"a\nb\nc\n");
    }

    #[test]
    fn append_lines_rejects_every_line_before_writing() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("tokens.jsonl");
        fs::write(&p, b"a\n").unwrap();
        let lines = vec!["b".to_string(), format!("{}\nc", "x".repeat(10))];
        let err = append_lines(&p, &lines, Access::Private).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(fs::read(&p).unwrap(), b"a\n");
    }

    #[test]
    fn append_line_rejects_a_newline_inside() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("events.jsonl");
        fs::write(&p, b"a\n").unwrap();
        let err = append_line(&p, "a\nb", Access::Private).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(fs::read(&p).unwrap(), b"a\n");
        let missing = tmp.path().join("missing.jsonl");
        let err = append_line(&missing, "a\nb", Access::Private).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!missing.exists());
    }

    #[test]
    fn append_line_rejects_a_line_over_4096_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("events.jsonl");
        let too_long = "x".repeat(MAX_LINE_BYTES);
        let err = append_line(&p, &too_long, Access::Private).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!p.exists());
        let fits = "x".repeat(MAX_LINE_BYTES - 1);
        append_line(&p, &fits, Access::Private).unwrap();
        assert_eq!(fs::read(&p).unwrap().len(), MAX_LINE_BYTES);
    }

    #[test]
    fn append_line_measures_the_limit_in_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("events.jsonl");
        // 2047 × 'ä' = 4094 bytes, with the newline 4095: fits.
        append_line(&p, &"ä".repeat(2047), Access::Private).unwrap();
        assert_eq!(fs::read(&p).unwrap().len(), 4095);
        // 2048 × 'ä' = 4096 bytes, with the newline 4097: refused.
        let err = append_line(&p, &"ä".repeat(2048), Access::Private).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(fs::read(&p).unwrap().len(), 4095);
    }

    #[test]
    #[cfg(unix)]
    fn a_symlink_to_a_file_is_written_through_and_stays_a_link() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let dotfiles = tmp.path().join("dotfiles");
        fs::create_dir(&dotfiles).unwrap();
        let target = dotfiles.join("settings.json");
        fs::write(&target, b"old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        let link = tmp.path().join("settings.json");
        symlink(&target, &link).unwrap();

        write_atomic(&link, b"new", Access::Private).unwrap();

        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link must stay a link"
        );
        assert_eq!(fs::read(&target).unwrap(), b"new", "the target is written");
        assert_eq!(
            fs::read(&link).unwrap(),
            b"new",
            "the link reads the new bytes"
        );
        assert_eq!(mode(&target), 0o640, "the target keeps its mode");
        assert_eq!(names_in(&dotfiles), vec!["settings.json"]);
        assert_eq!(names_in(tmp.path()), vec!["dotfiles", "settings.json"]);
    }

    #[test]
    #[cfg(unix)]
    fn a_chain_of_two_symlinks_is_written_through() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("real.json");
        fs::write(&target, b"old").unwrap();
        let first = tmp.path().join("first.json");
        symlink(&target, &first).unwrap();
        let second = tmp.path().join("second.json");
        symlink(&first, &second).unwrap();

        write_atomic(&second, b"new", Access::Private).unwrap();

        assert!(fs::symlink_metadata(&first)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(fs::symlink_metadata(&second)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(
            names_in(tmp.path()),
            vec!["first.json", "real.json", "second.json"]
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_dangling_symlink_is_refused_and_creates_nothing() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("missing.json");
        let link = tmp.path().join("settings.json");
        symlink(&target, &link).unwrap();

        let err = write_atomic(&link, b"new", Access::Private).unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(
            err.to_string().contains(&link.display().to_string()),
            "the error must name the link: {err}"
        );
        assert!(!target.exists(), "no file is created at the target");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the dangling link is left as it was"
        );
        assert_eq!(names_in(tmp.path()), vec!["settings.json"]);
    }

    #[cfg(windows)]
    mod windows {
        use super::super::*;
        use super::names_in;
        use std::os::windows::fs::OpenOptionsExt;
        use std::sync::mpsc;
        use std::thread;

        /// FILE_SHARE_READ | FILE_SHARE_WRITE: no delete sharing.
        const SHARE_READ_WRITE: u32 = 1 | 2;
        /// FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE.
        const SHARE_READ_WRITE_DELETE: u32 = 1 | 2 | 4;

        /// Open `path` in another thread with `share_mode`, return once it is
        /// open, and keep it open for `hold` or until the returned sender fires.
        fn hold_open(
            path: &Path,
            share_mode: u32,
            hold: Duration,
        ) -> (thread::JoinHandle<()>, mpsc::Sender<()>) {
            let path = path.to_path_buf();
            let (opened_tx, opened_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let holder = thread::spawn(move || {
                let file = OpenOptions::new()
                    .read(true)
                    .share_mode(share_mode)
                    .open(&path)
                    .unwrap();
                opened_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(hold);
                drop(file);
            });
            opened_rx.recv().unwrap();
            (holder, release_tx)
        }

        #[test]
        fn write_waits_for_a_holder_without_delete_sharing() {
            let tmp = tempfile::tempdir().unwrap();
            let p = tmp.path().join(".credentials.json");
            fs::write(&p, b"old").unwrap();
            let (holder, _release) = hold_open(&p, SHARE_READ_WRITE, Duration::from_millis(300));
            let started = Instant::now();
            write_atomic(&p, b"new", Access::Private).unwrap();
            assert!(
                started.elapsed() >= Duration::from_millis(200),
                "the write must have waited for the holder, took {:?}",
                started.elapsed()
            );
            holder.join().unwrap();
            assert_eq!(fs::read(&p).unwrap(), b"new");
            assert_eq!(names_in(tmp.path()), vec![".credentials.json"]);
        }

        #[test]
        fn rename_gives_up_after_its_budget_with_the_os_error() {
            let tmp = tempfile::tempdir().unwrap();
            let p = tmp.path().join(".credentials.json");
            fs::write(&p, b"old").unwrap();
            let (holder, release) = hold_open(&p, SHARE_READ_WRITE, Duration::from_secs(60));
            let tmp_file = temp_path(&p);
            fs::write(&tmp_file, b"new").unwrap();
            let started = Instant::now();
            let err = rename_with_retry(&tmp_file, &p, Duration::from_millis(200)).unwrap_err();
            let took = started.elapsed();
            assert_eq!(err.raw_os_error(), Some(5), "{err}");
            assert!(
                took >= Duration::from_millis(200) && took < RENAME_RETRY,
                "the retry must stop at its budget, took {took:?}"
            );
            release.send(()).unwrap();
            holder.join().unwrap();
            assert_eq!(fs::read(&p).unwrap(), b"old");
        }

        #[test]
        fn failed_replace_keeps_the_old_content_and_no_temp_file() {
            let tmp = tempfile::tempdir().unwrap();
            let p = tmp.path().join(".credentials.json");
            fs::write(&p, b"old").unwrap();
            let (holder, release) = hold_open(&p, SHARE_READ_WRITE, Duration::from_secs(60));
            let err = write_atomic(&p, b"new", Access::Private).unwrap_err();
            assert_eq!(err.raw_os_error(), Some(5), "{err}");
            release.send(()).unwrap();
            holder.join().unwrap();
            assert_eq!(fs::read(&p).unwrap(), b"old");
            assert_eq!(names_in(tmp.path()), vec![".credentials.json"]);
        }

        #[test]
        fn write_over_a_holder_with_delete_sharing_succeeds_at_once() {
            let tmp = tempfile::tempdir().unwrap();
            let p = tmp.path().join(".credentials.json");
            fs::write(&p, b"old").unwrap();
            let (holder, release) = hold_open(&p, SHARE_READ_WRITE_DELETE, Duration::from_secs(60));
            let started = Instant::now();
            write_atomic(&p, b"new", Access::Private).unwrap();
            assert!(
                started.elapsed() < Duration::from_millis(100),
                "no retry expected, took {:?}",
                started.elapsed()
            );
            release.send(()).unwrap();
            holder.join().unwrap();
            assert_eq!(fs::read(&p).unwrap(), b"new");
        }
    }
}
