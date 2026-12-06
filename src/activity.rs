use anyhow::{Context, Result, bail, ensure};
use ferrisetw::{
    EventRecord,
    parser::{Parser, Pointer},
    provider::Provider,
    schema_locator::SchemaLocator,
    trace::{TraceTrait, UserTrace},
};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Storage::FileSystem::{FILE_FLAG_DELETE_ON_CLOSE, QueryDosDeviceW},
    System::Diagnostics::Etw::{
        CONTROLTRACE_HANDLE, ControlTraceW, EVENT_TRACE_CONTROL_QUERY, EVENT_TRACE_PROPERTIES,
    },
};

pub const QUIET: Duration = Duration::from_secs(10);
const DELIVERY_MARGIN: Duration = Duration::from_secs(2);
const PROVIDER: &str = "edd08927-9cc4-4e65-b970-c2560fb5c289";
const NAME_EVENTS: u64 = 0x10;
const FILE_EVENTS: u64 = 0x20;
const CREATE_EVENTS: u64 = 0x80;
const READ_EVENTS: u64 = 0x100;
const WRITE_EVENTS: u64 = 0x200;
const CREATE: u16 = 12;
const CLEANUP: u16 = 13;
const CLOSE: u16 = 14;
const READ: u16 = 15;
const WRITE: u16 = 16;

#[derive(Default)]
struct Activity {
    objects: HashMap<usize, String>,
    names: HashMap<usize, String>,
    recent: HashMap<String, Instant>,
    probe_read: bool,
    #[cfg(test)]
    reads: std::collections::HashSet<(String, u32)>,
    last_prune: Option<Instant>,
}

impl Activity {
    fn touch(&mut self, path: String, now: Instant) {
        if self.last_prune.is_none_or(|last| now - last >= QUIET) {
            self.recent
                .retain(|_, seen| now - *seen < QUIET + DELIVERY_MARGIN);
            self.last_prune = Some(now);
        }
        self.recent.insert(path, now);
    }

    fn quiet(&self, path: &str, observed_since: Instant, now: Instant) -> bool {
        let since = self
            .recent
            .get(path)
            .copied()
            .unwrap_or(observed_since)
            .max(observed_since);
        now.saturating_duration_since(since) >= QUIET + DELIVERY_MARGIN
    }
}

pub struct Monitor {
    _trace: UserTrace,
    trace_name: Vec<u16>,
    mapped_roots: Vec<String>,
    devices: HashMap<String, String>,
    state: Arc<Mutex<Activity>>,
    ended: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    started: Instant,
}

impl Monitor {
    pub fn start(roots: &[String], data_dir: &Path, cancelled: Arc<AtomicBool>) -> Result<Self> {
        let probe_id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let name = format!("Porzadnik-{}-{probe_id}", std::process::id());
        let probe = data_dir.join(format!("{name}.probe"));
        // FILE_FLAG_DELETE_ON_CLOSE keeps the probe out of the index and removes it on exit.
        let mut probe_file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(7)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(&probe)?;
        probe_file.write_all(b"test")?;
        probe_file.flush()?;

        let mut devices = HashMap::new();
        let probe_path = probe
            .to_str()
            .context("Nieobsługiwana ścieżka katalogu danych.")?;
        for path in roots.iter().map(String::as_str).chain([probe_path]) {
            let path = path.strip_prefix(r"\\?\").unwrap_or(path);
            let drive = path
                .get(..2)
                .filter(|drive| drive.as_bytes()[1] == b':')
                .context("Obserwacja wymaga lokalnej ścieżki z literą dysku.")?;
            let drive = drive.to_ascii_uppercase();
            if !devices.contains_key(&drive) {
                devices.insert(drive.clone(), device(&drive)?);
            }
        }
        let mapped_roots: Vec<_> = roots
            .iter()
            .map(|root| device_path(&devices, root))
            .collect::<Result<_>>()?;
        let probe_key = device_path(&devices, probe_path)?;
        let state = Arc::new(Mutex::new(Activity::default()));
        let callback_state = Arc::clone(&state);
        let callback_roots = mapped_roots.clone();
        let provider = Provider::by_guid(PROVIDER)
            .any(NAME_EVENTS | FILE_EVENTS | CREATE_EVENTS | READ_EVENTS | WRITE_EVENTS)
            .level(4)
            .add_callback(move |record, locator| {
                observe(
                    &callback_state,
                    &callback_roots,
                    &probe_key,
                    record,
                    locator,
                );
            })
            .build();

        let (trace, handle) = UserTrace::new().named(name.clone()).enable(provider).start()
            .map_err(|error| {
                let _ = ferrisetw::trace::stop_trace_by_name(&name);
                anyhow::anyhow!(
                    "Nie można uruchomić obserwacji ETW. Uruchom program z uprawnieniami ETW, np. jako administrator. {error:?}"
                )
            })?;
        let ended = Arc::new(AtomicBool::new(false));
        let thread_ended = Arc::clone(&ended);
        thread::spawn(move || {
            let _ = UserTrace::process_from_handle(handle);
            thread_ended.store(true, Ordering::Release);
        });

        let monitor = Self {
            _trace: trace,
            trace_name: name.encode_utf16().chain([0]).collect(),
            mapped_roots,
            devices,
            state,
            ended,
            cancelled,
            started: Instant::now(),
        };

        // Open a new handle after the session starts so ETW reports its path and read.
        let mut data = [0; 4];
        fs::OpenOptions::new()
            .read(true)
            .share_mode(7)
            .open(&probe)?
            .read_exact(&mut data)?;
        while monitor.started.elapsed() < Duration::from_secs(6) {
            monitor.check()?;
            if monitor.state.lock().unwrap().probe_read {
                return Ok(monitor);
            }
            thread::sleep(Duration::from_millis(100));
        }
        bail!(
            "Test ETW: Windows nie dostarczył zdarzenia odczytu. Indeksowanie zostało wstrzymane."
        )
    }

    pub fn check(&self) -> Result<()> {
        ensure!(
            !self.cancelled.load(Ordering::Relaxed),
            "Operacja została anulowana."
        );
        ensure!(
            !self.ended.load(Ordering::Acquire),
            "Obserwacja ETW została przerwana."
        );
        #[repr(C)]
        struct Query {
            properties: EVENT_TRACE_PROPERTIES,
            names: [u16; 2048],
        }
        let mut query = Query {
            properties: Default::default(),
            names: [0; 2048],
        };
        query.properties.Wnode.BufferSize = size_of::<Query>() as u32;
        query.properties.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
        query.properties.LogFileNameOffset = query.properties.LoggerNameOffset + 2048;
        // The extra allocation holds the two strings returned by ControlTraceW.
        let status = unsafe {
            ControlTraceW(
                CONTROLTRACE_HANDLE { Value: 0 },
                self.trace_name.as_ptr(),
                &mut query.properties,
                EVENT_TRACE_CONTROL_QUERY,
            )
        };
        ensure!(status == 0, "Nie można sprawdzić stanu ETW (kod {status}).");
        let p = query.properties;
        ensure!(
            p.EventsLost == 0 && p.RealTimeBuffersLost == 0 && p.LogBuffersLost == 0,
            "ETW utracił zdarzenia. Uruchom skan ponownie."
        );
        Ok(())
    }

    pub fn wait_quiet_window(&self, since: Instant) -> Result<()> {
        let duration = QUIET + DELIVERY_MARGIN;
        while let Some(remaining) = duration.checked_sub(since.elapsed()) {
            self.check()?;
            thread::sleep(remaining.min(Duration::from_millis(250)));
        }
        Ok(())
    }

    pub fn key(&self, path: &str) -> Result<String> {
        let key = device_path(&self.devices, path)?;
        ensure!(
            in_roots(&self.mapped_roots, &key),
            "Plik jest poza obserwowanymi katalogami."
        );
        Ok(key)
    }

    pub fn quiet(&self, key: &str, since: Instant) -> bool {
        self.state
            .lock()
            .unwrap()
            .quiet(key, since.max(self.started), Instant::now())
    }
}

fn device(drive: &str) -> Result<String> {
    let name: Vec<_> = drive.encode_utf16().chain([0]).collect();
    let mut buffer = [0; 32768];
    // Both buffers are valid for the duration of the call and the drive is NUL-terminated.
    let size = unsafe { QueryDosDeviceW(name.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
    ensure!(size != 0, "Nie można rozpoznać dysku {drive}.");
    let end = buffer
        .iter()
        .position(|&value| value == 0)
        .unwrap_or(size as usize);
    let device = String::from_utf16(&buffer[..end])?.to_lowercase();
    ensure!(
        device.starts_with(r"\device\harddiskvolume"),
        "Obserwacja wymaga lokalnego woluminu Windows ({drive})."
    );
    Ok(device)
}

fn device_path(devices: &HashMap<String, String>, path: &str) -> Result<String> {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let drive = path
        .get(..2)
        .context("Brak litery dysku.")?
        .to_ascii_uppercase();
    let device = devices.get(&drive).context("Dysk nie jest obserwowany.")?;
    Ok(format!("{device}{}", path[2..].to_lowercase()))
}

fn in_roots(roots: &[String], path: &str) -> bool {
    roots.iter().any(|root| {
        path.strip_prefix(root.trim_end_matches('\\'))
            .and_then(|tail| tail.strip_prefix('\\'))
            .is_some_and(|tail| !tail.is_empty() && !tail.contains('\\'))
    })
}

fn observe(
    state: &Mutex<Activity>,
    roots: &[String],
    probe: &str,
    record: &EventRecord,
    locator: &SchemaLocator,
) {
    let id = record.event_id();
    if !matches!(id, 10 | 11 | CREATE | CLEANUP | CLOSE | READ | WRITE) {
        return;
    }
    let Ok(schema) = locator.event_schema(record) else {
        return;
    };
    let parser = Parser::create(record, &schema);
    let object = parser
        .try_parse::<Pointer>("FileObject")
        .ok()
        .map(|value| *value);
    let key = parser
        .try_parse::<Pointer>("FileKey")
        .ok()
        .map(|value| *value);
    let mut state = state.lock().unwrap();

    if matches!(id, 10 | 11 | CREATE) {
        let slot = if id == CREATE { object } else { key.or(object) };
        let Some(slot) = slot else { return };
        let path = parser
            .try_parse::<String>("FileName")
            .ok()
            .map(|name| name.to_lowercase());
        let path = path.filter(|path| {
            path == probe || (record.process_id() != std::process::id() && in_roots(roots, path))
        });
        let slots = if id == CREATE {
            &mut state.objects
        } else {
            &mut state.names
        };
        slots.remove(&slot);
        if id != 11
            && let Some(path) = path
        {
            slots.insert(slot, path.clone());
            if id == CREATE {
                state.touch(path, Instant::now());
            }
        }
        return;
    }

    let path = object
        .and_then(|id| state.objects.get(&id))
        .or_else(|| key.and_then(|id| state.names.get(&id)))
        .cloned();
    if id == CLOSE
        && let Some(object) = object
    {
        state.objects.remove(&object);
    }
    if let Some(path) = path {
        if id == READ && path == probe {
            state.probe_read = true;
        }
        #[cfg(test)]
        if id == READ {
            state.reads.insert((path.clone(), record.process_id()));
        }
        state.touch(path, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_window_restarts_after_activity() {
        let mut activity = Activity::default();
        let start = Instant::now();
        let delay = QUIET + DELIVERY_MARGIN;
        let path = "plik.log";
        assert!(!activity.quiet(path, start, start + Duration::from_secs(9)));
        activity.touch(path.into(), start + Duration::from_secs(9));
        assert!(!activity.quiet(path, start, start + delay));
        assert!(activity.quiet(path, start, start + Duration::from_secs(9) + delay));
        assert!(!activity.quiet(path, start + delay, start + delay));
    }

    #[test]
    fn root_matching_observes_only_direct_files() {
        let roots = vec![r"\device\harddiskvolume1\folder".into()];
        assert!(in_roots(&roots, r"\device\harddiskvolume1\folder\file.log"));
        assert!(!in_roots(
            &roots,
            r"\device\harddiskvolume1\folder2\file.log"
        ));
        assert!(!in_roots(
            &roots,
            r"\device\harddiskvolume1\folder\child\file.log"
        ));
    }

    #[test]
    #[ignore = "wymaga uprawnień do obserwacji Microsoft-Windows-Kernel-File"]
    fn windows_etw_reads_from_another_process() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().canonicalize()?;
        let root = path.to_str().context("Nieobsługiwana ścieżka testowa.")?;
        let file = path.join("active.log");
        fs::write(&file, b"hello")?;
        let monitor = Monitor::start(&[root.to_owned()], &path, Arc::default())?;
        let key = monitor.key(file.to_str().unwrap())?;
        let mut reader = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "activity::tests::read_fixture"])
            .env("PORZADNIK_TEST_FILE", &file)
            .spawn()?;
        let expected = (key, reader.id());
        ensure!(
            reader.wait()?.success(),
            "Proces testowy nie odczytał pliku."
        );
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            monitor.check()?;
            if monitor.state.lock().unwrap().reads.contains(&expected) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        bail!("ETW nie dostarczył zdarzenia READ dla pliku i identyfikatora procesu testowego.")
    }

    #[test]
    fn read_fixture() -> Result<()> {
        if let Some(path) = std::env::var_os("PORZADNIK_TEST_FILE") {
            assert_eq!(fs::read(path)?, b"hello");
        }
        Ok(())
    }
}
