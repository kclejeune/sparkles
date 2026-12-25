//! The daily token ledger and the accounting anomalies of a dataset (spec C22 §3.5),
//! kept in `<db>/graphrag/ledger.json` so that a restart does not reset them.
//!
//! Every build and refresh of a dataset in this process shares one [`DatasetLedger`],
//! found by the dataset's directory, so their reservations come out of the same day. A
//! reservation is written durably before its request can be sent, and a reservation
//! that cannot be written is refused. The file carries a format version, and a reader
//! refuses a version it does not know rather than starting from an empty ledger.

use super::budget::{Anomaly, DayLedger, Persist};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Weak};

/// The format of a ledger that holds nothing of a named report configuration, which
/// older releases read.
pub const LEDGER_VERSION: u32 = 1;
/// The format of a ledger that divides its day by configuration or names one in an
/// anomaly (spec C22b). An older release refuses it, and so cannot lose a charge.
pub const LEDGER_VERSION_NAMED: u32 = 2;
/// The anomalies kept, the latest last.
pub const MAX_ANOMALIES: usize = 32;
/// The largest ledger file read, in bytes.
pub const MAX_LEDGER_BYTES: u64 = 1 << 20;

/// Create `dir` inside the database directory `db` and flush `db`, so that a file
/// written in `dir` survives a power loss. `db` is flushed on every call, since an
/// earlier call may have created `dir` and then failed to flush.
pub fn create_dir_durably(db: &Path, dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    std::fs::File::open(db)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = db;
    Ok(())
}

/// The file of a database directory.
pub fn path_in(db: &Path) -> PathBuf {
    db.join("graphrag").join("ledger.json")
}

/// `graphrag/ledger.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LedgerFile {
    pub version: u32,
    #[serde(default)]
    pub day: DayLedger,
    #[serde(default)]
    pub anomalies: Vec<Anomaly>,
}

impl Default for LedgerFile {
    fn default() -> LedgerFile {
        LedgerFile {
            version: LEDGER_VERSION,
            day: DayLedger::default(),
            anomalies: Vec::new(),
        }
    }
}

impl LedgerFile {
    /// Parse a ledger, refusing an unknown version before any other member.
    pub fn parse(bytes: &[u8]) -> Result<LedgerFile, String> {
        #[derive(Deserialize)]
        struct Probe {
            version: Option<serde_json::Value>,
        }
        let p: Probe = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        match p.version.as_ref().and_then(|v| v.as_u64()) {
            Some(v) if v == u64::from(LEDGER_VERSION) || v == u64::from(LEDGER_VERSION_NAMED) => {}
            Some(v) => {
                return Err(format!(
                    "the token ledger has format version {v}, and this server reads versions {LEDGER_VERSION} and {LEDGER_VERSION_NAMED}"
                ));
            }
            None => return Err("the token ledger has no version".into()),
        }
        let f: LedgerFile = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if f.version == LEDGER_VERSION && f.names_configurations() {
            return Err("a version 1 token ledger names report configurations".into());
        }
        f.day.check()?;
        if f.anomalies.len() > MAX_ANOMALIES {
            return Err(format!(
                "the token ledger holds more than {MAX_ANOMALIES} anomalies"
            ));
        }
        Ok(f)
    }

    fn names_configurations(&self) -> bool {
        !self.day.configurations.is_empty()
            || self.anomalies.iter().any(|a| a.configuration.is_some())
    }

    /// The ledger of a database directory, empty when there is none.
    pub fn load(db: &Path) -> Result<LedgerFile, String> {
        let path = path_in(db);
        match std::fs::metadata(&path) {
            Ok(m) if m.len() > MAX_LEDGER_BYTES => Err("the token ledger is too large".into()),
            Ok(_) => LedgerFile::parse(&std::fs::read(&path).map_err(|e| e.to_string())?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(LedgerFile::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Write the ledger durably: a new file, a flush and a rename.
    pub fn save(&self, db: &Path) -> std::io::Result<()> {
        let path = path_in(db);
        let dir = path.parent().expect("the ledger has a directory");
        create_dir_durably(db, dir)?;
        let tmp = dir.join("ledger.json.tmp");
        {
            let mut f = std::fs::File::create(&tmp)?;
            let stamped = LedgerFile {
                version: if self.names_configurations() {
                    LEDGER_VERSION_NAMED
                } else {
                    LEDGER_VERSION
                },
                ..self.clone()
            };
            f.write_all(&serde_json::to_vec(&stamped).expect("serializable"))?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &path)?;
        #[cfg(unix)]
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    }

    /// Record an anomaly, keeping the latest [`MAX_ANOMALIES`].
    pub fn record(&mut self, a: Anomaly) {
        self.anomalies.push(a);
        let over = self.anomalies.len().saturating_sub(MAX_ANOMALIES);
        self.anomalies.drain(..over);
    }
}

/// Called with each new anomaly, for its inbox notice and metric.
pub type OnAnomaly = Box<dyn Fn(&Anomaly) + Send + Sync>;

/// The ledger a dataset's builds share in this process.
pub struct DatasetLedger {
    db: PathBuf,
    /// the daily ledger the builds' [`super::budget::Ledger`]s reserve from
    pub day: Arc<Mutex<DayLedger>>,
    file: Mutex<LedgerFile>,
    on_anomaly: Mutex<Option<OnAnomaly>>,
}

static OPEN: LazyLock<Mutex<HashMap<PathBuf, Weak<DatasetLedger>>>> =
    LazyLock::new(Default::default);

impl DatasetLedger {
    /// The ledger of a database directory, shared with every other build of it in this
    /// process. A ledger file of an unknown version or that cannot be read refuses.
    pub fn open(db: &Path) -> Result<Arc<DatasetLedger>, String> {
        let key = db.canonicalize().unwrap_or_else(|_| db.to_path_buf());
        let mut open = OPEN.lock();
        if let Some(l) = open.get(&key).and_then(Weak::upgrade) {
            return Ok(l);
        }
        let file = LedgerFile::load(db)?;
        let l = Arc::new(DatasetLedger {
            db: db.to_path_buf(),
            day: Arc::new(Mutex::new(file.day.clone())),
            file: Mutex::new(file),
            on_anomaly: Mutex::new(None),
        });
        open.retain(|_, w| w.strong_count() > 0);
        open.insert(key, Arc::downgrade(&l));
        Ok(l)
    }

    /// Set what an anomaly raises besides its record.
    pub fn on_anomaly(&self, f: OnAnomaly) {
        *self.on_anomaly.lock() = Some(f);
    }

    /// The anomalies recorded, the latest last.
    pub fn anomalies(&self) -> Vec<Anomaly> {
        self.file.lock().anomalies.clone()
    }
}

impl Persist for DatasetLedger {
    /// The file's day always follows the latest day given, also when a write fails, so
    /// a later write (of the day or of an anomaly) carries every settled usage. A failed
    /// reservation's rollback is written the same way, so the file never under-counts.
    fn day(&self, d: &DayLedger) -> Result<(), String> {
        let mut f = self.file.lock();
        f.day = d.clone();
        f.save(&self.db).map_err(|e| e.to_string())
    }

    fn anomaly(&self, a: &Anomaly) {
        {
            let mut f = self.file.lock();
            f.record(a.clone());
            if let Err(e) = f.save(&self.db) {
                tracing::warn!(target: "sparkles::graphrag", "the token ledger cannot record an anomaly: {e}");
            }
        }
        if let Some(cb) = &*self.on_anomaly.lock() {
            cb(a);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphrag::budget::{Ledger, Source};

    fn anomaly(i: u64) -> Anomaly {
        Anomaly {
            provider: "p".into(),
            model: "m".into(),
            source: Source::ByteBound,
            reserved: i,
            reported: i + 1,
            configuration: None,
        }
    }

    #[test]
    fn reservations_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        {
            let dl = DatasetLedger::open(dir.path()).unwrap();
            let l = Ledger::new(1_000, 100, dl.day.clone(), || 9).persisted(dl.clone());
            l.reserve_for_test(60).unwrap();
        }
        // a new process reads the same day
        OPEN.lock().clear();
        let dl = DatasetLedger::open(dir.path()).unwrap();
        let day = dl.day.lock().clone();
        assert_eq!((day.day, day.used), (9, 60));
        let l = Ledger::new(1_000, 100, dl.day.clone(), || 9).persisted(dl.clone());
        assert!(
            l.reserve_for_test(60).is_err(),
            "the day's budget carried over"
        );
        assert!(l.reserve_for_test(40).is_ok());
    }

    #[test]
    fn builds_of_one_dataset_share_the_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let a = DatasetLedger::open(dir.path()).unwrap();
        let b = DatasetLedger::open(dir.path()).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn an_unwritable_ledger_refuses_the_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let dl = DatasetLedger::open(dir.path()).unwrap();
        // a file where the directory should be makes every write fail
        std::fs::write(dir.path().join("graphrag"), b"x").unwrap();
        let l = Ledger::new(1_000, 1_000, dl.day.clone(), || 3).persisted(dl.clone());
        let e = l.reserve_for_test(10).unwrap_err();
        assert!(e.contains("ledger"), "{e}");
        assert_eq!(dl.day.lock().used, 0, "nothing stays reserved");
        assert_eq!(l.build_used(), 0);
    }

    /// An overrun whose day write fails is still on disk after the next write.
    #[test]
    fn a_failed_day_write_is_carried_by_the_next_write() {
        let dir = tempfile::tempdir().unwrap();
        let dl = DatasetLedger::open(dir.path()).unwrap();
        let l = Ledger::new(1_000, 1_000, dl.day.clone(), || 4).persisted(dl.clone());
        let day = l.reserve_for_test(100).unwrap();
        // a directory where the temporary file goes makes the next writes fail
        let tmp = dir.path().join("graphrag").join("ledger.json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        l.settle_for_test(100, day, 150);
        assert_eq!(LedgerFile::load(dir.path()).unwrap().day.used, 100);
        std::fs::remove_dir(&tmp).unwrap();
        dl.anomaly(&anomaly(1));
        let back = LedgerFile::load(dir.path()).unwrap();
        assert_eq!((back.day.day, back.day.used), (4, 150));
    }

    #[test]
    fn unknown_versions_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("graphrag")).unwrap();
        std::fs::write(path_in(dir.path()), br#"{"version": 3}"#).unwrap();
        let e = DatasetLedger::open(dir.path()).err().unwrap();
        assert!(e.contains("version 3"), "{e}");
    }

    /// Two configurations race for one dataset's day (spec C22b, A4): whatever the order,
    /// neither passes its own cap and their sum stays within the dataset's.
    #[test]
    fn configurations_share_one_day_under_a_race() {
        use crate::graphrag::configurations::{default_id, derived_id};
        let dir = tempfile::tempdir().unwrap();
        let dl = DatasetLedger::open(dir.path()).unwrap();
        let ids = [default_id(), derived_id("internal")];
        let granted: Vec<u64> = std::thread::scope(|s| {
            let runs: Vec<_> = ids
                .iter()
                .map(|id| {
                    let dl = dl.clone();
                    s.spawn(move || {
                        let l = Ledger::new(10_000, 100, dl.day.clone(), || 9)
                            .for_configuration(*id, 70)
                            .persisted(dl);
                        (0..40).filter(|_| l.reserve_for_test(3).is_ok()).count() as u64 * 3
                    })
                })
                .collect();
            runs.into_iter().map(|r| r.join().unwrap()).collect()
        });
        assert!(granted.iter().all(|g| *g <= 70), "{granted:?}");
        assert_eq!(granted.iter().sum::<u64>(), 99, "{granted:?}");
        // the split survives a restart, in the format older releases refuse
        let back = LedgerFile::load(dir.path()).unwrap();
        assert_eq!(back.version, LEDGER_VERSION_NAMED);
        assert_eq!(back.day.used, 99);
        assert_eq!(ids.map(|i| back.day.used_by(i)).to_vec(), granted);
    }

    /// What the single form spent stays charged to the default identity and to the
    /// dataset once configurations are named, and a new configuration adds no allowance.
    #[test]
    fn naming_configurations_keeps_the_days_charges() {
        use crate::graphrag::configurations::{default_id, derived_id};
        let dir = tempfile::tempdir().unwrap();
        let dl = DatasetLedger::open(dir.path()).unwrap();
        let single = Ledger::new(1_000, 100, dl.day.clone(), || 9).persisted(dl.clone());
        single.reserve_for_test(80).unwrap();
        assert_eq!(
            LedgerFile::load(dir.path()).unwrap().version,
            LEDGER_VERSION,
            "older releases keep reading a single configuration's ledger"
        );
        let run = |id, share| {
            Ledger::new(1_000, 100, dl.day.clone(), || 9)
                .for_configuration(id, share)
                .persisted(dl.clone())
        };
        let e = run(default_id(), 85).reserve_for_test(10).unwrap_err();
        assert!(e.contains("5 remain in the configuration's"), "{e}");
        let other = derived_id("other");
        let e = run(other, 1_000).reserve_for_test(30).unwrap_err();
        assert!(e.contains("20 remain in budget.tokensPerDay"), "{e}");
        let l = run(other, 1_000);
        let day = l.reserve_for_test(20).unwrap();
        l.settle_for_test(20, day, 5);
        let d = dl.day.lock().clone();
        assert_eq!(
            (d.used, d.used_by(other), d.used_by(default_id())),
            (85, 5, 80)
        );
        // an overrun is charged to its own configuration, and names it
        let day = l.reserve_for_test(5).unwrap();
        l.settle_for_test(5, day, 12);
        assert_eq!(dl.day.lock().used_by(other), 17);
        assert_eq!(dl.anomalies()[0].configuration, Some(other));
    }

    #[test]
    fn a_ledger_whose_parts_pass_the_whole_is_refused() {
        let id = crate::graphrag::configurations::derived_id("a");
        let v = |version: u32, used: u64| {
            format!(
                r#"{{"version": {version}, "day": {{"day": 1, "used": {used}, "configurations": {{"{id}": 5}}}}}}"#
            )
        };
        assert!(LedgerFile::parse(v(2, 5).as_bytes()).is_ok());
        assert!(LedgerFile::parse(v(2, 4).as_bytes()).is_err());
        assert!(LedgerFile::parse(v(1, 5).as_bytes()).is_err());
    }

    #[test]
    fn anomalies_are_recorded_and_raised() {
        let dir = tempfile::tempdir().unwrap();
        let dl = DatasetLedger::open(dir.path()).unwrap();
        let raised = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let r = raised.clone();
        dl.on_anomaly(Box::new(move |_| {
            r.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        for i in 0..(MAX_ANOMALIES as u64 + 3) {
            dl.anomaly(&anomaly(i));
        }
        assert_eq!(
            raised.load(std::sync::atomic::Ordering::SeqCst),
            MAX_ANOMALIES + 3
        );
        assert_eq!(dl.anomalies().len(), MAX_ANOMALIES);
        let back = LedgerFile::load(dir.path()).unwrap();
        assert_eq!(back.anomalies.len(), MAX_ANOMALIES);
        assert_eq!(
            back.anomalies.last().unwrap().reserved,
            MAX_ANOMALIES as u64 + 2
        );
    }
}
