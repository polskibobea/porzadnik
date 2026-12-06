use super::{
    File, Index, Monitor, PAGE, checked_dir, inspect_with_access, local_directory,
    normalize_extension, old_enough, plain, record_issue, rename_open_file,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{ErrorCode, OptionalExtension, params};
use std::{
    fs, io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    sync::atomic::AtomicBool,
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_NOT_SAME_DEVICE},
    Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
};

#[derive(Clone)]
pub struct MoveRule {
    pub id: i64,
    pub root: String,
    pub extension: String,
    pub destination: String,
}

#[derive(Clone)]
pub struct MoveCandidate {
    pub file: File,
    pub destination: PathBuf,
    rule_id: i64,
}

pub struct CategorizationPreview {
    pub count: usize,
    pub page: usize,
    pub candidates: Vec<MoveCandidate>,
}

impl Index {
    pub(super) fn move_rules(&self) -> Result<Vec<MoveRule>> {
        let mut statement = self
            .db
            .prepare("SELECT id, root, ext, destination FROM move_rules ORDER BY root, ext")?;
        Ok(statement
            .query_map([], |row| {
                Ok(MoveRule {
                    id: row.get(0)?,
                    root: row.get(1)?,
                    extension: row.get(2)?,
                    destination: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_move_rule(
        &self,
        id: Option<i64>,
        root: &str,
        extension: &str,
        destination: &Path,
    ) -> Result<()> {
        let extension = normalize_extension(extension)?;
        ensure!(
            self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM roots WHERE path=?1)",
                [root],
                |row| row.get::<_, bool>(0)
            )?,
            "Wybierz folder źródłowy z listy indeksowanych katalogów."
        );
        checked_dir(root).context("Folder źródłowy jest niedostępny")?;
        let destination = local_directory(destination).context("Sprawdź folder docelowy")?;
        ensure!(
            root.to_lowercase() != destination.to_lowercase(),
            "Wybierz inny folder docelowy niż źródłowy."
        );
        ensure!(
            self.data_dir
                .to_str()
                .is_none_or(|path| path.to_lowercase() != destination.to_lowercase()),
            "Katalog bazy danych nie może być folderem docelowym."
        );
        let result = if let Some(id) = id {
            self.db.execute(
                "UPDATE move_rules SET root=?1, ext=?2, destination=?3 WHERE id=?4",
                params![root, extension, destination, id],
            )
        } else {
            self.db.execute(
                "INSERT INTO move_rules(root, ext, destination) VALUES (?1, ?2, ?3)",
                params![root, extension, destination],
            )
        };
        let changed = result.map_err(|error| {
            if error.sqlite_error_code() == Some(ErrorCode::ConstraintViolation) {
                anyhow::anyhow!("Reguła dla .{extension} w tym folderze już istnieje.")
            } else {
                error.into()
            }
        })?;
        ensure!(changed == 1, "Edytowana reguła już nie istnieje.");
        Ok(())
    }

    pub fn remove_move_rule(&self, id: i64) -> Result<()> {
        self.db
            .execute("DELETE FROM move_rules WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn categorization_preview(&self, page: usize) -> Result<CategorizationPreview> {
        let count: usize = self.db.query_row(
            "SELECT count(*) FROM files f JOIN move_rules r ON f.root=r.root AND f.ext=r.ext
             WHERE f.file_id IS NOT NULL",
            [],
            |row| row.get(0),
        )?;
        let page = page.min(count.saturating_sub(1) / PAGE);
        let mut statement = self.db.prepare(
            "SELECT f.path, f.root, f.size, f.modified, f.created, f.ext, f.file_id,
                    r.destination, r.id
             FROM files f JOIN move_rules r ON f.root=r.root AND f.ext=r.ext
             WHERE f.file_id IS NOT NULL
             ORDER BY f.path LIMIT ?1 OFFSET ?2",
        )?;
        let candidates = statement
            .query_map(params![PAGE, page * PAGE], |row| {
                Ok((
                    File::from_row(row)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            })?
            .map(|row| {
                let (file, folder, rule_id) = row?;
                let destination = target_path(&file, &folder)?;
                Ok(MoveCandidate {
                    file,
                    destination,
                    rule_id,
                })
            })
            .collect::<Result<_>>()?;
        Ok(CategorizationPreview {
            count,
            page,
            candidates,
        })
    }

    pub fn categorize(
        &mut self,
        selected: Vec<MoveCandidate>,
        progress: impl Fn(String),
        cancelled: Arc<AtomicBool>,
    ) -> Result<String> {
        ensure!(!selected.is_empty(), "Zaznacz pliki do przeniesienia.");
        let mut roots: Vec<_> = selected
            .iter()
            .map(|candidate| candidate.file.root.clone())
            .collect();
        roots.sort_unstable();
        roots.dedup();
        progress("Sprawdzanie aktywności przed przeniesieniem…".into());
        let monitor = Monitor::start(&roots, &self.data_dir, cancelled)?;
        let observed = Instant::now();
        monitor.wait_quiet_window(observed)?;
        let mut moved = 0;
        let mut skipped = 0;
        let mut issues = Vec::new();
        let mut stopped = None;
        for candidate in &selected {
            if let Err(error) = monitor.check() {
                stopped = Some(format!("Przerwano kategoryzowanie. {error:#}"));
                break;
            }
            match self.move_candidate(candidate, |path| {
                monitor.check()?;
                Ok(monitor.quiet(&monitor.key(path)?, observed))
            }) {
                Ok(index_update) => {
                    moved += 1;
                    if let Err(error) = index_update {
                        stopped = Some(format!(
                            "Przeniesiono plik, ale zapis indeksu się nie powiódł. Przeskanuj katalogi. {error:#}"
                        ));
                        break;
                    }
                }
                Err(error) => {
                    skipped += 1;
                    record_issue(&mut issues, &candidate.file.path, format!("{error:#}"));
                }
            }
        }
        let mut summary = format!("Przeniesiono {moved}, pominięto {skipped}.");
        if let Some(reason) = stopped {
            let remaining = selected.len() - moved - skipped;
            summary.push_str(&format!(" Pozostało {remaining}.\n{reason}"));
        }
        for issue in issues {
            summary.push('\n');
            summary.push_str(&issue);
        }
        Ok(summary)
    }

    // The inner result reports an index error after the file has already moved.
    fn move_candidate(
        &mut self,
        candidate: &MoveCandidate,
        quiet: impl FnOnce(&str) -> Result<bool>,
    ) -> Result<rusqlite::Result<()>> {
        let saved = &candidate.file;
        let (indexed, folder) = self.db
            .query_row(
                "SELECT f.path, f.root, f.size, f.modified, f.created, f.ext, f.file_id, r.destination
                 FROM files f JOIN move_rules r ON f.root=r.root AND f.ext=r.ext
                 WHERE f.path=?1 AND r.id=?2 AND f.file_id IS NOT NULL",
                params![saved.path, candidate.rule_id],
                |row| Ok((File::from_row(row)?, row.get::<_, String>(7)?)),
            )
            .optional()?
            .context("Wpis lub reguła zmieniły się od podglądu.")?;
        let target = target_path(saved, &folder)?;
        ensure!(
            indexed == *saved && target == candidate.destination,
            "Wpis lub reguła zmieniły się od podglądu."
        );
        checked_dir(&saved.root)?;
        let (current, handle) = inspect_with_access(&saved.root, Path::new(&saved.path), DELETE)?
            .context("Ścieżka nie wskazuje na zwykły plik w katalogu.")?;
        ensure!(current == *saved, "Plik zmienił się od podglądu.");

        // Omitting delete sharing keeps the destination directory in place during the move.
        let destination_directory = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&folder)
            .context("Nie można otworzyć folderu docelowego")?;
        let metadata = destination_directory.metadata()?;
        ensure!(
            metadata.is_dir() && plain(&metadata),
            "Wybierz zwykły folder docelowy."
        );
        checked_dir(&folder).context("Sprawdź folder docelowy")?;
        let destination = target
            .to_str()
            .context("Nieobsługiwana ścieżka docelowa.")?;

        let transaction = self.db.transaction()?;
        let indexed_destination: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM roots WHERE path=?1)",
            [&folder],
            |row| row.get(0),
        )?;
        if indexed_destination {
            transaction.execute("DELETE FROM files WHERE path=?1", [destination])?;
            transaction.execute(
                "UPDATE files SET path=?1, root=?2 WHERE path=?3",
                params![destination, folder, saved.path],
            )?;
        } else {
            transaction.execute("DELETE FROM files WHERE path=?1", [&saved.path])?;
        }
        ensure!(
            old_enough(current.modified)? && quiet(&saved.path)?,
            "Wykryto niedawną aktywność lub modyfikację pliku."
        );
        rename_open_file(&handle, &target).map_err(|error| {
            match error
                .downcast_ref::<io::Error>()
                .and_then(io::Error::raw_os_error)
                .map(|code| code as u32)
            {
                Some(ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS) => {
                    error.context("W folderze docelowym istnieje już plik o tej nazwie")
                }
                Some(ERROR_NOT_SAME_DEVICE) => {
                    error.context("Folder docelowy jest na innym woluminie")
                }
                _ => error.context("Nie można przenieść pliku do folderu docelowego"),
            }
        })?;
        Ok(transaction.commit())
    }
}

fn target_path(file: &File, folder: &str) -> Result<PathBuf> {
    let name = Path::new(&file.path)
        .file_name()
        .context("Brak nazwy pliku.")?;
    Ok(Path::new(folder).join(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::FileTimes,
        time::{Duration, SystemTime},
    };

    fn write_settled(path: &Path) -> Result<()> {
        fs::write(path, b"source")?;
        fs::File::options().write(true).open(path)?.set_times(
            FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(60)),
        )?;
        Ok(())
    }

    #[test]
    fn matches_only_direct_files_of_the_configured_source_and_extension() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("source");
        let other = temp.path().join("other");
        let target = temp.path().join("target");
        fs::create_dir_all(source.join("subfolder"))?;
        fs::create_dir(&other)?;
        fs::create_dir(&target)?;
        write_settled(&source.join("match.PDF"))?;
        write_settled(&source.join("other.txt"))?;
        write_settled(&source.join("subfolder").join("ignored.pdf"))?;
        write_settled(&other.join("other.pdf"))?;

        let data = temp.path().join("db");
        let index = Index::open(data.clone())?;
        index.add_root(&source)?;
        index.add_root(&other)?;
        index.set_rule("pdf", 7)?;
        let root = local_directory(&source)?;
        assert!(index.save_move_rule(None, &root, "pdf", &source).is_err());
        index.save_move_rule(None, &root, ".PDF", &target)?;
        assert!(index.save_move_rule(None, &root, "pdf", &target).is_err());
        drop(index);

        let mut index = Index::open(data)?;
        let view = index.view()?;
        assert_eq!(view.move_rules[0].extension, "pdf");
        assert_eq!(view.rules, [("pdf".to_owned(), 7)]);
        index.scan_observed(&view.roots, |_| {}, || Ok(()), |_| Ok(true))?;
        let preview = index.categorization_preview(0)?;
        assert_eq!(preview.count, 1);
        assert_eq!(
            preview.candidates[0].destination,
            target.canonicalize()?.join("match.PDF")
        );
        index.remove_root(&root)?;
        assert!(index.view()?.move_rules.is_empty());
        assert_eq!(index.categorization_preview(0)?.count, 0);
        Ok(())
    }

    #[test]
    fn move_revalidates_rule_file_and_destination_and_updates_the_index() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        let other = temp.path().join("other");
        for directory in [&source, &target, &other] {
            fs::create_dir(directory)?;
        }
        let mut index = Index::open(temp.path().join("db"))?;
        index.add_root(&source)?;
        index.add_root(&target)?;
        let root = local_directory(&source)?;
        index.save_move_rule(None, &root, "pdf", &target)?;
        let view = index.view()?;
        let path = source.join("report.pdf");
        let destination = target.join("report.pdf");
        write_settled(&path)?;
        index.scan_observed(&view.roots, |_| {}, || Ok(()), |_| Ok(true))?;
        let selected = index.categorization_preview(0)?.candidates.remove(0);

        let id = view.move_rules[0].id;
        index.save_move_rule(Some(id), &root, "pdf", &other)?;
        assert!(index.move_candidate(&selected, |_| Ok(true)).is_err());
        assert!(!other.join("report.pdf").exists());
        index.save_move_rule(Some(id), &root, "pdf", &target)?;

        let busy = fs::File::open(&path)?;
        assert!(index.move_candidate(&selected, |_| Ok(true)).is_err());
        drop(busy);
        assert!(index.move_candidate(&selected, |_| Ok(false)).is_err());

        fs::write(&destination, b"existing")?;
        assert!(index.move_candidate(&selected, |_| Ok(true)).is_err());
        assert_eq!(fs::read(&path)?, b"source");
        assert_eq!(fs::read(&destination)?, b"existing");
        assert_eq!(index.categorization_preview(0)?.count, 1);
        fs::remove_file(&destination)?;

        let old_path = source.join("original.pdf");
        fs::rename(&path, &old_path)?;
        write_settled(&path)?;
        assert!(index.move_candidate(&selected, |_| Ok(true)).is_err());
        fs::remove_file(&path)?;
        fs::rename(&old_path, &path)?;

        index.move_candidate(&selected, |_| Ok(true))??;
        assert!(!path.exists());
        assert_eq!(fs::read(&destination)?, b"source");
        assert_eq!(index.categorization_preview(0)?.count, 0);
        assert_eq!(index.view()?.count, 1);
        index.save_move_rule(None, &local_directory(&target)?, "pdf", &source)?;
        assert_eq!(index.categorization_preview(0)?.count, 1);
        Ok(())
    }

    #[test]
    #[ignore = "wymaga uprawnień ETW"]
    fn windows_scan_and_categorize_temporary_file() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        fs::create_dir(&source)?;
        fs::create_dir(&target)?;
        let path = source.join("report.pdf");
        write_settled(&path)?;
        let mut index = Index::open(temp.path().join("db"))?;
        index.add_root(&source)?;
        index.save_move_rule(None, &local_directory(&source)?, "pdf", &target)?;
        let cancelled = Arc::new(AtomicBool::new(false));
        index.scan(|_| {}, Arc::clone(&cancelled))?;
        let selected = index.categorization_preview(0)?.candidates;
        let report = index.categorize(selected, |_| {}, cancelled)?;
        assert_eq!(report, "Przeniesiono 1, pominięto 0.");
        assert!(!path.exists());
        assert_eq!(fs::read(target.join("report.pdf"))?, b"source");
        assert_eq!(index.view()?.count, 0);
        Ok(())
    }
}
