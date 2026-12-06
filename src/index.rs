use crate::activity::{Monitor, QUIET};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use std::{
    fs::{self, Metadata},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
};

const DAY: i64 = 86_400_000_000_000;
pub const PAGE: usize = 200;
const BATCH: usize = 256;

#[derive(Default)]
pub struct View {
    pub roots: Vec<String>,
    pub rules: Vec<(String, i64)>,
    pub count: i64,
    pub total_bytes: i64,
}

pub struct Preview {
    pub count: i64,
    pub bytes: i64,
    pub files: Vec<File>,
    pub page: usize,
}

#[derive(Clone, Debug)]
pub struct File {
    pub path: String,
    pub root: String,
    pub size: i64,
    pub modified: i64,
    created: String,
    ext: String,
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
             CREATE TABLE IF NOT EXISTS files(
                 path TEXT PRIMARY KEY, root TEXT NOT NULL REFERENCES roots(path) ON DELETE CASCADE,
                 size INTEGER NOT NULL, modified INTEGER NOT NULL, created TEXT NOT NULL,
                 ext TEXT NOT NULL, scan INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS files_by_root_scan ON files(root, scan);
             CREATE INDEX IF NOT EXISTS files_by_ext_age ON files(ext, modified);",
        )?;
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
            count,
            total_bytes,
        })
    }

    pub fn add_root(&self, path: &Path) -> Result<()> {
        ensure!(
            plain(&fs::symlink_metadata(path)?) && path.is_dir(),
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
        let data_dir = self
            .data_dir
            .to_str()
            .context("Nieobsługiwana ścieżka katalogu danych.")?;
        ensure!(
            path.to_lowercase() != data_dir.to_lowercase(),
            "Katalog bazy danych nie może być skanowany."
        );
        self.db
            .execute("INSERT OR IGNORE INTO roots VALUES (?1)", [path])?;
        Ok(())
    }

    pub fn remove_root(&self, root: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM roots WHERE path = ?1", [root])?;
        Ok(())
    }

    pub fn set_rule(&self, ext: &str, days: i64) -> Result<()> {
        let ext = ext
            .trim()
            .strip_prefix('.')
            .unwrap_or(ext.trim())
            .to_lowercase();
        ensure!(
            !ext.is_empty()
                && !ext.contains(['.', '/', '\\', ':', '*', '?', '"', '<', '>', '|'])
                && !ext
                    .chars()
                    .any(|character| character.is_whitespace() || character.is_control()),
            "Wpisz pojedyncze rozszerzenie, np. log."
        );
        ensure!((1..=36500).contains(&days), "Podaj od 1 do 36500 dni.");
        self.db.execute(
            "INSERT INTO rules VALUES (?1, ?2) ON CONFLICT(ext) DO UPDATE SET days = excluded.days",
            params![ext, days],
        )?;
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
        let scan = timestamp(SystemTime::now())?;
        let mut written = 0;
        let mut skipped = 0;
        let mut errors = Vec::new();
        monitor.wait_quiet_window(observed)?;

        for root in &roots {
            monitor.check()?;
            progress(format!(
                "Skanowanie {} · {} zapisanych",
                display_path(root),
                written
            ));
            let directory = match checked_dir(root).and_then(|()| Ok(fs::read_dir(root)?)) {
                Ok(directory) => directory,
                Err(error) => {
                    errors.push(format!("{}: {error:#}", display_path(root)));
                    continue;
                }
            };
            let mut complete = true;
            let mut batch = Vec::with_capacity(BATCH);
            for item in directory {
                let item = match item {
                    Ok(item) => item,
                    Err(error) => {
                        complete = false;
                        skipped += 1;
                        if errors.len() < 5 {
                            errors.push(format!("{}: {error}", display_path(root)));
                        }
                        continue;
                    }
                };
                match item.file_type() {
                    Ok(kind) if kind.is_file() => batch.push(item.path()),
                    Ok(_) => continue,
                    Err(error) => {
                        complete = false;
                        skipped += 1;
                        if errors.len() < 5 {
                            errors.push(format!("{}: {error}", item.path().display()));
                        }
                        continue;
                    }
                }
                if batch.len() == BATCH {
                    let result = self.index_batch(&monitor, root, &batch, observed, scan)?;
                    written += result.0;
                    skipped += result.1;
                    batch.clear();
                    progress(format!(
                        "Skanowanie {} · {} zapisanych",
                        display_path(root),
                        written
                    ));
                }
            }
            if !batch.is_empty() {
                let result = self.index_batch(&monitor, root, &batch, observed, scan)?;
                written += result.0;
                skipped += result.1;
            }
            if complete {
                monitor.check()?;
                self.db.execute(
                    "DELETE FROM files WHERE root = ?1 AND scan <> ?2",
                    params![root, scan],
                )?;
            }
        }

        let mut summary = format!("Skan zakończony. Zapisano {written}, pominięto {skipped}.");
        if !errors.is_empty() {
            summary.push_str(&format!("\n{}", errors.join("\n")));
        }
        Ok(summary)
    }

    fn index_batch(
        &mut self,
        monitor: &Monitor,
        root: &str,
        paths: &[PathBuf],
        observed: Instant,
        scan: i64,
    ) -> Result<(usize, usize)> {
        let deadline = Instant::now() + QUIET + Duration::from_secs(4);
        let mut pending = paths.to_vec();
        let mut written = 0;
        let mut skipped = 0;
        while !pending.is_empty() {
            monitor.check()?;
            checked_dir(root)?;
            let transaction = self.db.transaction()?;
            let mut upsert = transaction.prepare_cached(
                "INSERT INTO files(path, root, size, modified, created, ext, scan)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(path) DO UPDATE SET size=excluded.size, modified=excluded.modified,
                    created=excluded.created, ext=excluded.ext, scan=excluded.scan",
            )?;
            let mut mark_seen =
                transaction.prepare_cached("UPDATE files SET scan=?1 WHERE path=?2 AND root=?3")?;
            let mut deferred = Vec::new();
            for path in pending {
                let Ok(Some((file, _handle))) = inspect(root, &path) else {
                    if Instant::now() < deadline {
                        deferred.push(path);
                    } else {
                        if let Some(path) = path.to_str() {
                            mark_seen.execute(params![scan, path, root])?;
                        }
                        skipped += 1;
                    }
                    continue;
                };
                let key = monitor.key(&file.path)?;
                if monitor.quiet(&key, observed) && old_enough(file.modified)? {
                    upsert.execute(params![
                        file.path,
                        file.root,
                        file.size,
                        file.modified,
                        file.created,
                        file.ext,
                        scan
                    ])?;
                    written += 1;
                } else if Instant::now() < deadline {
                    deferred.push(path);
                } else {
                    mark_seen.execute(params![scan, file.path, root])?;
                    skipped += 1;
                }
            }
            drop(upsert);
            drop(mark_seen);
            monitor.check()?;
            transaction.commit()?;
            pending = deferred;
            if !pending.is_empty() {
                thread::sleep(Duration::from_millis(250));
            }
        }
        Ok((written, skipped))
    }

    pub fn preview(&self, page: usize) -> Result<Preview> {
        let now = timestamp(SystemTime::now())?;
        let (count, bytes) = self.db.query_row(
            "SELECT count(*), coalesce(sum(f.size), 0) FROM files f JOIN rules r ON f.ext = r.ext
             WHERE f.modified <= ?1 - r.days * ?2",
            params![now, DAY],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut statement = self.db.prepare(
            "SELECT f.path, f.root, f.size, f.modified, f.created, f.ext
             FROM files f JOIN rules r ON f.ext = r.ext
             WHERE f.modified <= ?1 - r.days * ?2
             ORDER BY f.modified, f.path LIMIT ?3 OFFSET ?4",
        )?;
        let files = statement
            .query_map(params![now, DAY, PAGE, page.saturating_mul(PAGE)], |row| {
                Ok(File {
                    path: row.get(0)?,
                    root: row.get(1)?,
                    size: row.get(2)?,
                    modified: row.get(3)?,
                    created: row.get(4)?,
                    ext: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Preview {
            count,
            bytes,
            files,
            page,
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
            monitor.check()?;
            let result = self.recycle_one(&monitor, observed, &file);
            match result {
                Ok(true) => removed += 1,
                Ok(false) => skipped += 1,
                Err(error) => {
                    skipped += 1;
                    if errors.len() < 5 {
                        errors.push(format!("{}: {error:#}", display_path(&file.path)));
                    }
                }
            }
        }
        let mut summary = format!("Przeniesiono do Kosza {removed}, pominięto {skipped}.");
        if !errors.is_empty() {
            summary.push_str(&format!("\n{}", errors.join("\n")));
        }
        Ok(summary)
    }

    fn recycle_one(&self, monitor: &Monitor, observed: Instant, saved: &File) -> Result<bool> {
        let path = Path::new(&saved.path);
        let mut rule = self.db.prepare(
            "SELECT r.days FROM rules r JOIN files f ON f.ext = r.ext
             WHERE f.path=?1 AND f.root=?2 AND f.size=?3 AND f.modified=?4 AND f.created=?5",
        )?;
        let mut result = rule.query(params![
            saved.path,
            saved.root,
            saved.size,
            saved.modified,
            saved.created
        ])?;
        let Some(row) = result.next()? else {
            return Ok(false);
        };
        let days: i64 = row.get(0)?;
        checked_dir(&saved.root)?;
        let Some((current, handle)) = inspect(&saved.root, path)? else {
            return Ok(false);
        };
        if current.modified != saved.modified
            || current.created != saved.created
            || current.size != saved.size
            || current.ext != saved.ext
            || current.modified > timestamp(SystemTime::now())? - days * DAY
            || !monitor.quiet(&monitor.key(&saved.path)?, observed)
        {
            return Ok(false);
        }
        drop(handle);
        trash::delete(path).context("Windows odmówił przeniesienia pliku do Kosza")?;
        self.db
            .execute("DELETE FROM files WHERE path=?1", [&saved.path])?;
        Ok(true)
    }
}

fn inspect(root: &str, path: &Path) -> Result<Option<(File, fs::File)>> {
    if path.parent() != Some(Path::new(root)) || !plain(&fs::symlink_metadata(path)?) {
        return Ok(None);
    }
    // Ask only for metadata and deny sharing with open data handles. Do not follow a replaced link.
    let handle = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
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
    };
    Ok(Some((file, handle)))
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
                "INSERT INTO files VALUES (?1, ?2, ?3, ?4, '0', ?5, 1)",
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
}
