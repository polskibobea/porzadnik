mod categorization;

use crate::activity::{Monitor, QUIET};
use anyhow::{Context, Result, ensure};
pub use categorization::{CategorizationPreview, MoveCandidate, MoveRule};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    fs::{self, Metadata},
    io,
    mem::offset_of,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_NOT_SUPPORTED,
        ERROR_SHARING_VIOLATION,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
        FILE_RENAME_INFO, FileIdInfo, FileRenameInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx, SetFileInformationByHandle,
    },
};

const DAY: i64 = 86_400_000_000_000;
pub const PAGE: usize = 200;
const BATCH: usize = 256;

#[derive(Default)]
pub struct View {
    pub roots: Vec<String>,
    pub rules: Vec<(String, i64)>,
    pub move_rules: Vec<MoveRule>,
    pub count: i64,
    pub total_bytes: i64,
}

pub struct Preview {
    pub count: i64,
    pub bytes: i64,
    pub files: Vec<File>,
    pub page: usize,
    pub as_of: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub path: String,
    pub root: String,
    pub size: i64,
    pub modified: i64,
    created: String,
    ext: String,
    file_id: Vec<u8>,
}

impl File {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            path: row.get(0)?,
            root: row.get(1)?,
            size: row.get(2)?,
            modified: row.get(3)?,
            created: row.get(4)?,
            ext: row.get(5)?,
            file_id: row.get(6)?,
        })
    }
}

#[derive(Default)]
struct ScanReport {
    written: usize,
    skipped: usize,
    issues: Vec<String>,
}

#[derive(PartialEq, Eq)]
enum Coverage {
    Complete,
    Partial,
    Unavailable,
}

struct ScannedRoot<'a> {
    path: &'a str,
    coverage: Coverage,
    deferred: Vec<PathBuf>,
}

impl ScannedRoot<'_> {
    fn check_access(&mut self, report: &mut ScanReport) -> bool {
        if let Err(error) = checked_dir(self.path) {
            self.mark_unavailable(report, error);
            return false;
        }
        true
    }

    fn mark_unavailable(&mut self, report: &mut ScanReport, error: anyhow::Error) {
        self.coverage = Coverage::Unavailable;
        self.deferred.clear();
        record_issue(&mut report.issues, self.path, format!("{error:#}"));
    }
}

pub struct Index {
    db: Connection,
    data_dir: PathBuf,
    _lock: fs::File,
}

impl Index {
    pub fn open(data_dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&data_dir)?;
        let data_dir = data_dir.canonicalize()?;
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(data_dir.join("porzadnik.lock"))
            .context("Nie można zablokować katalogu danych. Zamknij inne okno Porządnika.")?;
        let db = Connection::open(data_dir.join("porzadnik.sqlite3"))?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS roots(path TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS rules(ext TEXT PRIMARY KEY, days INTEGER NOT NULL CHECK(days BETWEEN 1 AND 36500));
             CREATE TABLE IF NOT EXISTS move_rules(
                 id INTEGER PRIMARY KEY,
                 root TEXT NOT NULL REFERENCES roots(path) ON DELETE CASCADE,
                 ext TEXT NOT NULL,
                 destination TEXT NOT NULL,
                 UNIQUE(root, ext)
             );
             CREATE TABLE IF NOT EXISTS files(
                 path TEXT PRIMARY KEY, root TEXT NOT NULL REFERENCES roots(path) ON DELETE CASCADE,
                 size INTEGER NOT NULL, modified INTEGER NOT NULL, created TEXT NOT NULL,
                 ext TEXT NOT NULL, scan INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS files_by_root_scan ON files(root, scan);
             CREATE INDEX IF NOT EXISTS files_by_ext_age ON files(ext, modified);",
        )?;
        // Old rows remain in the index but require a new observation before cleanup.
        let has_file_id: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('files') WHERE name = 'file_id')",
            [],
            |row| row.get(0),
        )?;
        if !has_file_id {
            db.execute("ALTER TABLE files ADD COLUMN file_id BLOB", [])?;
        }
        Ok(Self {
            db,
            data_dir,
            _lock: lock,
        })
    }

    pub fn view(&self) -> Result<View> {
        let mut roots = self.db.prepare("SELECT path FROM roots ORDER BY path")?;
        let mut rules = self
            .db
            .prepare("SELECT ext, days FROM rules ORDER BY ext")?;
        let (count, total_bytes) = self.db.query_row(
            "SELECT count(*), coalesce(sum(size), 0) FROM files",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(View {
            roots: roots
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?,
            rules: rules
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?,
            move_rules: self.move_rules()?,
            count,
            total_bytes,
        })
    }

    pub fn add_root(&self, path: &Path) -> Result<()> {
        let path = local_directory(path)?;
        let data_dir = self
            .data_dir
            .to_str()
            .context("Nieobsługiwana ścieżka katalogu danych.")?;
        ensure!(
            path.to_lowercase() != data_dir.to_lowercase(),
            "Katalog bazy danych nie może być skanowany."
        );
        self.db
            .execute("INSERT OR IGNORE INTO roots VALUES (?1)", [&path])?;
        Ok(())
    }

    pub fn remove_root(&self, root: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM roots WHERE path = ?1", [root])?;
        Ok(())
    }

    pub fn set_rule(&self, ext: &str, days: i64) -> Result<()> {
        let ext = validate_rule(ext, days)?;
        self.db.execute(
            "INSERT INTO rules VALUES (?1, ?2) ON CONFLICT(ext) DO UPDATE SET days = excluded.days",
            params![ext, days],
        )?;
        Ok(())
    }

    pub fn edit_rule(&self, original: &str, ext: &str, days: i64) -> Result<()> {
        let ext = validate_rule(ext, days)?;
        let changed = self
            .db
            .execute(
                "UPDATE rules SET ext = ?1, days = ?2 WHERE ext = ?3",
                params![ext, days, original],
            )
            .map_err(|error| {
                if error.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
                    anyhow::anyhow!("Reguła dla rozszerzenia .{ext} już istnieje.")
                } else {
                    error.into()
                }
            })?;
        ensure!(changed == 1, "Edytowana reguła już nie istnieje.");
        Ok(())
    }

    pub fn remove_rule(&self, ext: &str) -> Result<()> {
        self.db.execute("DELETE FROM rules WHERE ext = ?1", [ext])?;
        Ok(())
    }

    pub fn scan(
        &mut self,
        progress: impl Fn(String),
        cancelled: Arc<AtomicBool>,
    ) -> Result<String> {
        let roots = self.view()?.roots;
        ensure!(!roots.is_empty(), "Dodaj katalog do indeksu.");
        progress("Uruchamianie obserwacji Windows…".into());
        let monitor = Monitor::start(&roots, &self.data_dir, cancelled)?;
        let observed = Instant::now();
        monitor.wait_quiet_window(observed)?;
        self.scan_observed(
            &roots,
            progress,
            || monitor.check(),
            |path| Ok(monitor.quiet(&monitor.key(path)?, observed)),
        )
    }

    fn scan_observed(
        &mut self,
        roots: &[String],
        progress: impl Fn(String),
        check: impl Fn() -> Result<()>,
        quiet: impl Fn(&str) -> Result<bool>,
    ) -> Result<String> {
        let scan = timestamp(SystemTime::now())?;
        let transaction = self.db.transaction()?;
        let mut report = ScanReport::default();
        let mut scanned = Vec::new();

        for root in roots {
            check()?;
            let mut current = ScannedRoot {
                path: root,
                coverage: Coverage::Complete,
                deferred: Vec::new(),
            };
            progress(format!(
                "Skanowanie {} · {} sprawdzonych",
                display_path(root),
                report.written
            ));
            match checked_dir(root).and_then(|()| Ok(fs::read_dir(root)?)) {
                Ok(directory) => {
                    let mut batch = Vec::with_capacity(BATCH);
                    for (number, item) in directory.enumerate() {
                        if number != 0 && number.is_multiple_of(BATCH) {
                            check()?;
                        }
                        let file = item.and_then(|entry| Ok((entry.file_type()?, entry.path())));
                        match file {
                            Ok((kind, path)) if kind.is_file() => batch.push(path),
                            Ok(_) => {}
                            Err(error) => {
                                current.coverage = Coverage::Partial;
                                report.skipped += 1;
                                record_issue(&mut report.issues, root, error);
                            }
                        }
                        if batch.len() == BATCH {
                            check()?;
                            if !current.check_access(&mut report) {
                                break;
                            }
                            current.deferred.extend(Self::index_batch(
                                &transaction,
                                root,
                                &batch,
                                scan,
                                &mut report,
                                &quiet,
                                true,
                            )?);
                            batch.clear();
                            progress(format!(
                                "Skanowanie {} · {} sprawdzonych",
                                display_path(root),
                                report.written
                            ));
                        }
                    }
                    if !batch.is_empty() && current.coverage != Coverage::Unavailable {
                        check()?;
                        if current.check_access(&mut report) {
                            current.deferred.extend(Self::index_batch(
                                &transaction,
                                root,
                                &batch,
                                scan,
                                &mut report,
                                &quiet,
                                true,
                            )?);
                        }
                    }
                }
                Err(error) => current.mark_unavailable(&mut report, error),
            }
            scanned.push(current);
        }

        let deadline = Instant::now() + QUIET + Duration::from_secs(4);
        while scanned.iter().any(|root| !root.deferred.is_empty()) {
            progress(format!(
                "Ponowne sprawdzanie zajętych plików · {} zapisanych",
                report.written
            ));
            for root in &mut scanned {
                for batch in std::mem::take(&mut root.deferred).chunks(BATCH) {
                    check()?;
                    if !root.check_access(&mut report) {
                        break;
                    }
                    root.deferred.extend(Self::index_batch(
                        &transaction,
                        root.path,
                        batch,
                        scan,
                        &mut report,
                        &quiet,
                        Instant::now() < deadline,
                    )?);
                }
            }
            if scanned.iter().any(|root| !root.deferred.is_empty()) {
                thread::sleep(
                    deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(250)),
                );
            }
        }

        let mut unavailable = 0;
        for mut root in scanned {
            if root.coverage != Coverage::Unavailable {
                root.check_access(&mut report);
            }
            if root.coverage == Coverage::Unavailable {
                unavailable += 1;
                let invalidated = transaction.execute(
                    "UPDATE files SET file_id=NULL WHERE root = ?1 AND scan = ?2 AND file_id IS NOT NULL",
                    params![root.path, scan],
                )?;
                report.written -= invalidated;
                report.skipped += invalidated;
            }
            let reconcile = if root.coverage == Coverage::Complete {
                "DELETE FROM files WHERE root = ?1 AND scan <> ?2"
            } else {
                "UPDATE files SET file_id=NULL WHERE root = ?1 AND scan <> ?2"
            };
            transaction.execute(reconcile, params![root.path, scan])?;
        }

        check()?;
        transaction.commit()?;
        let mut summary = format!(
            "Skan zakończony. Zapisano {}, pominięto {}.",
            report.written, report.skipped
        );
        if unavailable > 0 {
            summary.push_str(&format!(" Niedostępne katalogi: {unavailable}."));
        }
        if !report.issues.is_empty() {
            summary.push_str(&format!("\n{}", report.issues.join("\n")));
        }
        Ok(summary)
    }

    fn index_batch(
        db: &Connection,
        root: &str,
        paths: &[PathBuf],
        scan: i64,
        report: &mut ScanReport,
        quiet: &impl Fn(&str) -> Result<bool>,
        retry: bool,
    ) -> Result<Vec<PathBuf>> {
        let mut upsert = db.prepare_cached(
            "INSERT INTO files(path, root, size, modified, created, ext, scan, file_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(path) DO UPDATE SET root=excluded.root, size=excluded.size,
                modified=excluded.modified, created=excluded.created, ext=excluded.ext,
                scan=excluded.scan, file_id=excluded.file_id",
        )?;
        let mut mark_skipped =
            db.prepare_cached("UPDATE files SET scan=?1, file_id=NULL WHERE path=?2 AND root=?3")?;
        let mut deferred = Vec::new();
        for path in paths {
            let issue = match inspect(root, path) {
                Ok(Some((file, _handle))) => {
                    if quiet(&file.path)? && old_enough(file.modified)? {
                        upsert.execute(params![
                            file.path,
                            file.root,
                            file.size,
                            file.modified,
                            file.created,
                            file.ext,
                            scan,
                            file.file_id
                        ])?;
                        report.written += 1;
                        continue;
                    }
                    if retry {
                        deferred.push(path.clone());
                        continue;
                    }
                    "Wykryto niedawną aktywność lub modyfikację.".into()
                }
                Ok(None) => "Ścieżka nie wskazuje na zwykły plik w katalogu.".into(),
                Err(error) if retry && file_is_busy(&error) => {
                    deferred.push(path.clone());
                    continue;
                }
                Err(error) => format!("{error:#}"),
            };
            if let Some(path) = path.to_str() {
                mark_skipped.execute(params![scan, path, root])?;
            }
            report.skipped += 1;
            record_issue(&mut report.issues, &path.to_string_lossy(), issue);
        }
        Ok(deferred)
    }

    pub fn preview(&self, page: usize) -> Result<Preview> {
        self.preview_at(page, timestamp(SystemTime::now())?)
    }

    pub fn preview_at(&self, page: usize, as_of: i64) -> Result<Preview> {
        let (count, bytes) = self.db.query_row(
            "SELECT count(*), coalesce(sum(f.size), 0) FROM files f JOIN rules r ON f.ext = r.ext
             WHERE f.file_id IS NOT NULL AND f.modified <= ?1 - r.days * ?2",
            params![as_of, DAY],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut statement = self.db.prepare(
            "SELECT f.path, f.root, f.size, f.modified, f.created, f.ext, f.file_id
             FROM files f JOIN rules r ON f.ext = r.ext
             WHERE f.file_id IS NOT NULL AND f.modified <= ?1 - r.days * ?2
             ORDER BY f.modified, f.path LIMIT ?3 OFFSET ?4",
        )?;
        let files = statement
            .query_map(
                params![as_of, DAY, PAGE, page.saturating_mul(PAGE)],
                File::from_row,
            )?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Preview {
            count,
            bytes,
            files,
            page,
            as_of,
        })
    }

    pub fn recycle(
        &self,
        selected: Vec<File>,
        progress: impl Fn(String),
        cancelled: Arc<AtomicBool>,
    ) -> Result<String> {
        ensure!(!selected.is_empty(), "Zaznacz pliki do przeniesienia.");
        let mut roots: Vec<_> = selected.iter().map(|file| file.root.clone()).collect();
        roots.sort_unstable();
        roots.dedup();
        progress("Sprawdzanie aktywności przed przeniesieniem…".into());
        let monitor = Monitor::start(&roots, &self.data_dir, cancelled)?;
        let observed = Instant::now();
        monitor.wait_quiet_window(observed)?;
        let mut removed = 0;
        let mut skipped = 0;
        let mut errors = Vec::new();
        for file in selected {
            monitor.check().with_context(|| {
                format!("Przerwano sprzątanie. Przeniesiono {removed}, pominięto {skipped}.")
            })?;
            let result = self.recycle_one(
                &file,
                |path| {
                    monitor.check()?;
                    Ok(monitor.quiet(&monitor.key(path)?, observed))
                },
                |path| trash::delete(path).context("Windows odmówił przeniesienia pliku do Kosza"),
            );
            match result {
                Ok(()) => removed += 1,
                Err(error) => {
                    skipped += 1;
                    record_issue(&mut errors, &file.path, format!("{error:#}"));
                }
            }
        }
        let mut summary = format!("Przeniesiono do Kosza {removed}, pominięto {skipped}.");
        if !errors.is_empty() {
            summary.push_str(&format!("\n{}", errors.join("\n")));
        }
        Ok(summary)
    }

    fn recycle_one(
        &self,
        saved: &File,
        quiet: impl FnOnce(&str) -> Result<bool>,
        move_to_bin: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        let path = Path::new(&saved.path);
        let days: i64 = self
            .db
            .query_row(
                "SELECT r.days FROM rules r JOIN files f ON f.ext = r.ext
                 WHERE f.path=?1 AND f.root=?2 AND f.size=?3 AND f.modified=?4
                   AND f.created=?5 AND f.ext=?6 AND f.file_id=?7",
                params![
                    saved.path,
                    saved.root,
                    saved.size,
                    saved.modified,
                    saved.created,
                    saved.ext,
                    saved.file_id
                ],
                |row| row.get(0),
            )
            .optional()?
            .context("Wpis zmienił się od podglądu lub reguła została usunięta.")?;
        checked_dir(&saved.root)?;
        let (current, handle) = inspect_with_access(&saved.root, path, DELETE)?
            .context("Ścieżka nie wskazuje na zwykły plik w katalogu.")?;
        ensure!(current == *saved, "Plik zmienił się od podglądu.");
        ensure!(
            current.modified <= timestamp(SystemTime::now())? - days * DAY,
            "Plik nie spełnia aktualnej reguły wieku."
        );
        ensure!(quiet(&saved.path)?, "Wykryto niedawną aktywność pliku.");
        recycle_verified(handle, path, &saved.file_id, move_to_bin)?;
        self.db
            .execute("DELETE FROM files WHERE path=?1", [&saved.path])?;
        Ok(())
    }
}

fn inspect(root: &str, path: &Path) -> Result<Option<(File, fs::File)>> {
    inspect_with_access(root, path, 0)
}

fn validate_rule(ext: &str, days: i64) -> Result<String> {
    let ext = normalize_extension(ext)?;
    ensure!((1..=36500).contains(&days), "Podaj od 1 do 36500 dni.");
    Ok(ext)
}

fn normalize_extension(ext: &str) -> Result<String> {
    let ext = ext.trim();
    let ext = ext.strip_prefix('.').unwrap_or(ext).to_lowercase();
    ensure!(
        !ext.is_empty()
            && !ext.contains(['.', '/', '\\', ':', '*', '?', '"', '<', '>', '|'])
            && !ext
                .chars()
                .any(|character| character.is_whitespace() || character.is_control()),
        "Wpisz pojedyncze rozszerzenie, np. log."
    );
    Ok(ext)
}

fn inspect_with_access(
    root: &str,
    path: &Path,
    extra_access: u32,
) -> Result<Option<(File, fs::File)>> {
    if path.parent() != Some(Path::new(root)) || !plain(&fs::symlink_metadata(path)?) {
        return Ok(None);
    }
    // Data access makes Windows enforce the sharing mode. No contents are read.
    let handle = fs::OpenOptions::new()
        .access_mode(FILE_READ_DATA | FILE_READ_ATTRIBUTES | extra_access)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = handle.metadata()?;
    if !metadata.is_file() || !plain(&metadata) {
        return Ok(None);
    }
    let file = File {
        path: path.to_str().context("Nieobsługiwana nazwa pliku.")?.into(),
        root: root.into(),
        size: metadata.len().try_into()?,
        modified: timestamp(metadata.modified()?)?,
        created: metadata.creation_time().to_string(),
        ext: path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_lowercase(),
        file_id: file_id(&handle)?,
    };
    Ok(Some((file, handle)))
}

fn recycle_verified(
    handle: fs::File,
    path: &Path,
    expected_id: &[u8],
    move_to_bin: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let parent = path.parent().context("Brak katalogu pliku.")?;
    let name = path.file_name().context("Brak nazwy pliku.")?;
    // Keep failed or interrupted moves recoverable. Only ever remove an empty directory.
    let directory = tempfile::Builder::new()
        .prefix(".porzadnik-")
        .tempdir_in(parent)?
        .keep();
    let staged = directory.join(name);
    if let Err(error) = rename_open_file(&handle, &staged) {
        let _ = fs::remove_dir(&directory);
        return Err(error).context("Nie można przygotować pliku do przeniesienia");
    }

    // The shell needs a path and cannot move the file while the exclusive handle is held.
    // It receives the new, unique path instead of resolving the original name again.
    drop(handle);
    if let Err(error) = move_to_bin(&staged) {
        let restore = (|| -> Result<()> {
            let root = directory
                .to_str()
                .context("Nieobsługiwana ścieżka odzyskiwania.")?;
            checked_dir(root)?;
            let (current, handle) = inspect_with_access(root, &staged, DELETE)?
                .context("Brak zweryfikowanego pliku w katalogu odzyskiwania.")?;
            ensure!(
                current.file_id == expected_id,
                "Plik w katalogu odzyskiwania zmienił się."
            );
            rename_open_file(&handle, path)
        })();
        if let Err(restore_error) = restore {
            return Err(error).context(format!(
                "Nie udało się przywrócić pliku ({restore_error:#}). Sprawdź {}",
                staged.display()
            ));
        }
        let _ = fs::remove_dir(&directory);
        return Err(error);
    }
    let _ = fs::remove_dir(&directory);
    Ok(())
}

fn rename_open_file(handle: &fs::File, destination: &Path) -> Result<()> {
    let name: Vec<u16> = destination.as_os_str().encode_wide().chain([0]).collect();
    let name_offset = offset_of!(FILE_RENAME_INFO, FileName);
    let buffer_len =
        (name_offset + name.len() * size_of::<u16>()).max(size_of::<FILE_RENAME_INFO>());
    let mut buffer = vec![0usize; buffer_len.div_ceil(size_of::<usize>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    let name_len = ((name.len() - 1) * size_of::<u16>()).try_into()?;
    // Zero initialization leaves ReplaceIfExists false and RootDirectory null.
    // The buffer is aligned and includes enough trailing space for the terminated name.
    let result = unsafe {
        (*info).FileNameLength = name_len;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            info.cast::<u8>().add(name_offset).cast::<u16>(),
            name.len(),
        );
        SetFileInformationByHandle(
            handle.as_raw_handle(),
            FileRenameInfo,
            info.cast(),
            buffer_len.try_into()?,
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

fn file_id(handle: &fs::File) -> Result<Vec<u8>> {
    let mut info = FILE_ID_INFO::default();
    // The handle is live and the buffer has the layout required for FileIdInfo.
    let success = unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if success != 0 {
        let mut id = Vec::with_capacity(24);
        id.extend_from_slice(&info.VolumeSerialNumber.to_le_bytes());
        id.extend_from_slice(&info.FileId.Identifier);
        return Ok(id);
    }

    let error = io::Error::last_os_error();
    if !matches!(
        error.raw_os_error().map(|code| code as u32),
        Some(ERROR_INVALID_FUNCTION | ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED)
    ) {
        return Err(error).context("Nie można odczytać identyfikatora pliku");
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // Some volumes only expose the legacy file index.
    if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error()).context("Nie można odczytać identyfikatora pliku");
    }
    let mut id = Vec::with_capacity(12);
    id.extend_from_slice(&info.dwVolumeSerialNumber.to_le_bytes());
    id.extend_from_slice(&info.nFileIndexHigh.to_le_bytes());
    id.extend_from_slice(&info.nFileIndexLow.to_le_bytes());
    Ok(id)
}

fn file_is_busy(error: &anyhow::Error) -> bool {
    matches!(
        error
            .downcast_ref::<io::Error>()
            .and_then(io::Error::raw_os_error)
            .map(|code| code as u32),
        Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
    )
}

fn record_issue(issues: &mut Vec<String>, path: &str, reason: impl std::fmt::Display) {
    if issues.len() < 5 {
        issues.push(format!("{}: {reason}", display_path(path)));
    }
}

fn checked_dir(root: &str) -> Result<()> {
    let path = Path::new(root);
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && plain(&meta) && path.canonicalize()? == path,
        "Katalog jest niedostępny lub zmienił położenie."
    );
    Ok(())
}

fn local_directory(path: &Path) -> Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir() && plain(&metadata),
        "Wybierz zwykły katalog lokalny."
    );
    let path = path.canonicalize()?;
    let path = path
        .to_str()
        .context("Ścieżka zawiera nieobsługiwane znaki.")?;
    ensure!(
        path.strip_prefix(r"\\?\")
            .is_some_and(|path| path.as_bytes().get(1) == Some(&b':')),
        "Wybierz katalog na lokalnym dysku z literą."
    );
    Ok(path.to_owned())
}

fn plain(metadata: &Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

fn timestamp(time: SystemTime) -> Result<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => Ok(duration.as_nanos().try_into()?),
        Err(error) => {
            let nanos: i64 = error.duration().as_nanos().try_into()?;
            Ok(-nanos)
        }
    }
}

fn old_enough(modified: i64) -> Result<bool> {
    Ok(modified <= timestamp(SystemTime::now())? - QUIET.as_nanos() as i64)
}

pub fn display_path(path: &str) -> &str {
    path.strip_prefix(r"\\?\").unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, fs::FileTimes};

    fn cleanup_fixture() -> Result<(tempfile::TempDir, Index, Vec<String>, PathBuf)> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("root");
        fs::create_dir(&root)?;
        let mut index = Index::open(tmp.path().join("db"))?;
        index.add_root(&root)?;
        index.set_rule("log", 7)?;
        let roots = index.view()?.roots;
        let path = Path::new(&roots[0]).join("old.log");
        write_old_log(&path)?;
        index.scan_observed(&roots, |_| {}, || Ok(()), |_| Ok(true))?;
        Ok((tmp, index, roots, path))
    }

    fn write_old_log(path: &Path) -> Result<()> {
        let mut file = fs::File::create(path)?;
        use std::io::Write;
        file.write_all(b"log")?;
        file.set_times(
            FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(8 * 86_400)),
        )?;
        Ok(())
    }

    #[test]
    fn config_persists_more_than_ten_roots_and_normalizes_rules() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let data = tmp.path().join("data");
        let index = Index::open(data.clone())?;
        for number in 0..15 {
            let dir = tmp.path().join(format!("root-{number}"));
            fs::create_dir(&dir)?;
            index.add_root(&dir)?;
        }
        index.set_rule(".LOG", 30)?;
        index.set_rule("tmp", 7)?;
        index.set_rule("log", 21)?;
        assert!(index.set_rule("bad.ext", 3).is_err());
        assert!(index.set_rule("pdf", 0).is_err());
        drop(index);
        let index = Index::open(data)?;
        let view = index.view()?;
        assert_eq!(view.roots.len(), 15);
        assert_eq!(view.rules, [("log".into(), 21), ("tmp".into(), 7)]);
        index.remove_root(&view.roots[0])?;
        assert_eq!(index.view()?.roots.len(), 14);
        Ok(())
    }

    #[test]
    fn editing_rule_updates_original_and_preserves_existing_rule_on_collision() -> Result<()> {
        let (_tmp, index, _, _) = cleanup_fixture()?;
        index.set_rule("txt", 30)?;
        assert!(index.edit_rule("log", ".TXT", 10).is_err());
        assert_eq!(index.view()?.rules, [("log".into(), 7), ("txt".into(), 30)]);
        assert_eq!(index.preview(0)?.count, 1);
        index.edit_rule("log", ".JSON", 10)?;
        assert_eq!(
            index.view()?.rules,
            [("json".into(), 10), ("txt".into(), 30)]
        );
        assert_eq!(index.preview(0)?.count, 0);
        Ok(())
    }

    #[test]
    fn scan_checks_every_directory_before_retrying_busy_files() -> Result<()> {
        use std::{cell::RefCell, collections::HashSet};

        let tmp = tempfile::tempdir()?;
        let mut index = Index::open(tmp.path().join("index"))?;
        for (root, size) in [("first", BATCH + 1), ("second", 1)] {
            let directory = tmp.path().join(root);
            fs::create_dir(&directory)?;
            index.add_root(&directory)?;
            for number in 0..size {
                write_old_log(&directory.join(format!("{number}.log")))?;
            }
        }
        let roots = index.view()?.roots;
        let checked = RefCell::new(HashSet::new());
        let summary = index.scan_observed(
            &roots,
            |_| {},
            || Ok(()),
            |path| {
                let mut checked = checked.borrow_mut();
                if checked.insert(path.to_owned()) {
                    return Ok(false);
                }
                assert_eq!(checked.len(), BATCH + 2);
                Ok(true)
            },
        )?;
        assert!(summary.contains("pominięto 0"));
        assert_eq!(index.view()?.count, (BATCH + 2) as i64);
        Ok(())
    }

    #[test]
    fn preview_pages_use_the_same_reference_time() -> Result<()> {
        let (_tmp, index, roots, _) = cleanup_fixture()?;
        let root = &roots[0];
        index.db.execute("DELETE FROM files", [])?;
        index.set_rule("tmp", 30)?;
        let as_of = 40 * DAY;
        let mut insert = index.db.prepare(
            "INSERT INTO files(path, root, size, modified, created, ext, scan, file_id)
             VALUES (?1, ?2, 1, ?3, '0', ?4, 1, X'01')",
        )?;
        for number in 0..=PAGE {
            insert.execute(params![
                format!("{root}\\{number:03}.log"),
                root,
                20 * DAY,
                "log"
            ])?;
        }
        let newly_eligible = format!("{root}\\older.tmp");
        insert.execute(params![newly_eligible, root, 10 * DAY + 1, "tmp"])?;

        let first = index.preview_at(0, as_of)?;
        let second = index.preview_at(1, first.as_of)?;
        assert_eq!(first.count, (PAGE + 1) as i64);
        assert_eq!(first.count, second.count);
        assert_eq!(first.bytes, second.bytes);
        assert_eq!(second.files.len(), 1);
        assert_eq!(second.files[0].path, format!("{root}\\{PAGE:03}.log"));

        let refreshed = index.preview_at(0, as_of + 1)?;
        assert_eq!(refreshed.count, first.count + 1);
        assert_eq!(refreshed.files[0].path, newly_eligible);
        Ok(())
    }

    #[test]
    fn preview_uses_each_extensions_rule_and_sums_sizes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("root");
        fs::create_dir(&root)?;
        let index = Index::open(tmp.path().join("db"))?;
        index.add_root(&root)?;
        index.set_rule("tmp", 7)?;
        index.set_rule("log", 30)?;
        let root = &index.view()?.roots[0];
        let now = timestamp(SystemTime::now())?;
        for (name, ext, age, size) in [
            ("old.TMP", "tmp", 8, 320),
            ("old.log", "log", 30, 180),
            ("new.log", "log", 29, 1000),
            ("other.pdf", "pdf", 80, 777),
        ] {
            index.db.execute(
                "INSERT INTO files VALUES (?1, ?2, ?3, ?4, '0', ?5, 1, X'01')",
                params![format!("{root}\\{name}"), root, size, now - age * DAY, ext],
            )?;
        }
        let preview = index.preview(0)?;
        assert_eq!(
            (preview.count, preview.bytes, preview.files.len()),
            (2, 500, 2)
        );
        index.remove_root(root)?;
        assert_eq!(index.view()?.count, 0);
        Ok(())
    }

    #[test]
    fn reads_size_and_normalizes_extension_without_reading_contents() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let path = root.join("Test.LOG");
        fs::write(&path, [0; 713])?;
        let (file, _) = inspect(root.to_str().unwrap(), &path)?.unwrap();
        assert_eq!((file.size, file.ext.as_str()), (713, "log"));
        assert!(!old_enough(file.modified)?);
        Ok(())
    }

    #[test]
    fn old_index_preserves_records_but_requires_rescan_before_cleanup() -> Result<()> {
        let (tmp, index, roots, _) = cleanup_fixture()?;
        assert_eq!(index.preview(0)?.count, 1);
        index
            .db
            .execute("ALTER TABLE files DROP COLUMN file_id", [])?;
        drop(index);

        let mut index = Index::open(tmp.path().join("db"))?;
        assert_eq!(index.view()?.count, 1);
        assert_eq!(index.view()?.rules, [("log".into(), 7)]);
        assert_eq!(index.preview(0)?.count, 0);
        index.scan_observed(&roots, |_| {}, || Ok(()), |_| Ok(true))?;
        assert_eq!(index.preview(0)?.count, 1);
        Ok(())
    }

    #[test]
    fn scan_rolls_back_if_monitor_fails_before_commit() -> Result<()> {
        let (_tmp, mut index, roots, path) = cleanup_fixture()?;
        fs::rename(&path, path.with_file_name("new.log"))?;
        let observed_file = Cell::new(false);
        let result = index.scan_observed(
            &roots,
            |_| {},
            || {
                ensure!(!observed_file.get(), "Symulowana utrata zdarzeń ETW.");
                Ok(())
            },
            |_| {
                observed_file.set(true);
                Ok(true)
            },
        );
        assert!(result.unwrap_err().to_string().contains("utrata zdarzeń"));
        let preview = index.preview(0)?;
        assert_eq!(preview.count, 1);
        assert_eq!(Path::new(&preview.files[0].path), path);
        Ok(())
    }

    #[test]
    fn unavailable_directory_preserves_index_but_hides_unverified_candidates() -> Result<()> {
        let (_tmp, mut index, roots, path) = cleanup_fixture()?;
        let root = Path::new(&roots[0]);
        let moved = root.with_file_name("moved");
        fs::rename(root, &moved)?;
        let summary = index.scan_observed(&roots, |_| {}, || Ok(()), |_| Ok(true))?;
        assert!(summary.contains(display_path(&roots[0])));
        assert_eq!(index.view()?.count, 1);
        assert_eq!(index.preview(0)?.count, 0);

        fs::rename(moved, root)?;
        assert!(path.exists());
        index.scan_observed(&roots, |_| {}, || Ok(()), |_| Ok(true))?;
        assert_eq!(index.preview(0)?.count, 1);
        Ok(())
    }

    #[test]
    fn scan_keeps_other_results_when_a_directory_disappears_during_retry() -> Result<()> {
        let (tmp, mut index, mut roots, path) = cleanup_fixture()?;
        let disappearing = path.parent().unwrap();
        let renamed = disappearing.with_file_name("renamed");
        let deferred = disappearing.join("deferred.log");
        write_old_log(&deferred)?;
        let healthy = tmp.path().join("healthy");
        fs::create_dir(&healthy)?;
        write_old_log(&healthy.join("healthy.log"))?;
        index.add_root(&healthy)?;
        roots.push(healthy.canonicalize()?.to_str().unwrap().to_owned());

        let summary = index.scan_observed(
            &roots,
            |message| {
                if message.starts_with("Ponowne sprawdzanie") {
                    fs::rename(disappearing, &renamed).unwrap();
                }
            },
            || Ok(()),
            |path| Ok(!path.ends_with("deferred.log")),
        )?;
        assert!(summary.contains("Niedostępne katalogi: 1."));
        assert!(summary.contains(display_path(&roots[0])));
        assert!(summary.contains("Zapisano 1"));
        assert_eq!(index.view()?.count, 2);
        let preview = index.preview(0)?;
        assert_eq!(preview.count, 1);
        assert!(preview.files[0].path.ends_with("healthy.log"));
        Ok(())
    }

    #[test]
    fn file_that_disappears_during_scan_is_hidden_and_removed_on_next_scan() -> Result<()> {
        let (_tmp, mut index, roots, path) = cleanup_fixture()?;
        let checks = Cell::new(0);
        let summary = index.scan_observed(
            &roots,
            |_| {},
            || {
                checks.set(checks.get() + 1);
                if checks.get() == 2 {
                    fs::remove_file(&path)?;
                }
                Ok(())
            },
            |_| panic!("Zniknięty plik nie powinien być sprawdzany przez ETW."),
        )?;
        assert!(summary.contains("pominięto 1."));
        assert_eq!(index.view()?.count, 1);
        assert_eq!(index.preview(0)?.count, 0);

        index.scan_observed(&roots, |_| {}, || Ok(()), |_| Ok(true))?;
        assert_eq!(index.view()?.count, 0);
        Ok(())
    }

    #[test]
    fn cleanup_rejects_replaced_file_even_with_matching_metadata() -> Result<()> {
        let (_tmp, index, roots, path) = cleanup_fixture()?;
        let mut saved = index.preview(0)?.files.remove(0);
        fs::rename(&path, path.with_file_name("original.log"))?;
        write_old_log(&path)?;
        let (replacement, _) = inspect(&roots[0], &path)?.unwrap();
        assert_ne!(saved.file_id, replacement.file_id);
        assert_eq!(saved.size, replacement.size);
        saved.modified = replacement.modified;
        saved.created = replacement.created;
        index.db.execute(
            "UPDATE files SET modified=?1, created=?2 WHERE path=?3",
            params![saved.modified, saved.created, saved.path],
        )?;

        let error = index
            .recycle_one(&saved, |_| Ok(true), |_| panic!("Plik został podmieniony."))
            .unwrap_err();
        assert!(error.to_string().contains("zmienił się od podglądu"));
        assert!(path.exists());
        Ok(())
    }

    #[test]
    fn inspection_rejects_open_data_handles() -> Result<()> {
        let (_tmp, index, roots, path) = cleanup_fixture()?;
        let saved = index.preview(0)?.files.remove(0);
        for writer in [false, true] {
            let open_file = fs::OpenOptions::new()
                .read(!writer)
                .write(writer)
                .open(&path)?;
            let error = inspect(&roots[0], &path)
                .err()
                .context("Plik powinien być zajęty.")?;
            assert!(file_is_busy(&error));
            let error = index
                .recycle_one(&saved, |_| Ok(true), |_| panic!("Plik jest zajęty."))
                .unwrap_err();
            assert!(file_is_busy(&error));
            drop(open_file);
        }
        let (_, exclusive) = inspect(&roots[0], &path)?.unwrap();
        assert!(fs::File::open(&path).is_err());
        assert!(fs::OpenOptions::new().write(true).open(&path).is_err());
        drop(exclusive);
        assert!(fs::File::open(&path).is_ok());
        Ok(())
    }

    #[test]
    fn cleanup_checks_current_rule_and_activity_and_updates_index_after_move() -> Result<()> {
        let (_tmp, index, _, path) = cleanup_fixture()?;
        let saved = index.preview(0)?.files.remove(0);
        index.set_rule("log", 10)?;
        let error = index
            .recycle_one(&saved, |_| Ok(true), |_| panic!("Plik jest za młody."))
            .unwrap_err();
        assert!(error.to_string().contains("reguły wieku"));

        index.set_rule("log", 7)?;
        let error = index
            .recycle_one(&saved, |_| Ok(false), |_| panic!("Plik jest aktywny."))
            .unwrap_err();
        assert!(error.to_string().contains("aktywność"));

        let moved = path.with_file_name("moved.log");
        assert!(
            index
                .recycle_one(
                    &saved,
                    |_| Ok(true),
                    |staged| {
                        assert_ne!(staged, path);
                        assert!(!path.exists());
                        anyhow::bail!("Błąd przenoszenia.")
                    }
                )
                .is_err()
        );
        assert!(path.exists());
        assert_eq!(index.preview(0)?.count, 1);
        index.recycle_one(
            &saved,
            |_| Ok(true),
            |source| Ok(fs::rename(source, &moved)?),
        )?;
        assert!(!path.exists());
        assert!(moved.exists());
        assert_eq!(index.view()?.count, 0);
        Ok(())
    }

    #[test]
    #[ignore = "wymaga uprawnień ETW i dostępnego Kosza Windows"]
    fn windows_scan_and_recycle_temporary_file() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("files");
        fs::create_dir(&root)?;
        let path = root.join("porzadnik-test.log");
        write_old_log(&path)?;
        let contents = fs::read(&path)?;
        let mut index = Index::open(tmp.path().join("index"))?;
        index.add_root(&root)?;
        index.set_rule("log", 7)?;

        index.scan(|_| {}, Arc::default())?;
        let preview = index.preview(0)?;
        assert_eq!(preview.count, 1);
        let report = index.recycle(preview.files, |_| {}, Arc::default())?;
        assert_eq!(report, "Przeniesiono do Kosza 1, pominięto 0.");
        assert!(!path.exists());
        assert_eq!(index.preview(0)?.count, 0);

        let item = trash::os_limited::list()?
            .into_iter()
            .find(|item| {
                item.name == "porzadnik-test.log"
                    && item.original_parent.parent() == Some(root.as_path())
                    && item
                        .original_parent
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with(".porzadnik-"))
            })
            .context("Brak pliku testowego w Koszu.")?;
        let restored = item.original_path();
        fs::create_dir_all(&item.original_parent)?;
        trash::os_limited::restore_all([item])?;
        assert_eq!(fs::read(restored)?, contents);
        Ok(())
    }
}
