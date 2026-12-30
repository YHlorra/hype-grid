//! Durable private checkpoint and independently readable public snapshots.
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("store I/O: {0}")]
    Io(#[from] io::Error),
    #[error("SQLite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("invalid store path or identity")]
    Invalid,
    #[error("account already locked")]
    Locked,
    #[error("store scope mismatch")]
    Scope,
    #[error("unsupported store version")]
    Version,
    #[error("store integrity check failed")]
    Corrupt,
    #[error("SQLite WAL and FULL synchronous mode required")]
    Durability,
    #[error("stale store sequence: expected {expected}, found {actual}")]
    Conflict { expected: u64, actual: u64 },
    #[error("SQLite sequence exhausted")]
    Exhausted,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Record {
    pub seq: u64,
    pub at: i64,
    pub kind: String,
    pub state: Vec<u8>,
    pub snapshot: Vec<u8>,
}

fn digest(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.finalize().into()
}

/// Keep this guard for the executor's lifetime. All hosts on a machine must
/// supply the same protected local directory, independent of working directory.
#[must_use]
#[derive(Debug)]
pub struct AccountLock {
    _file: File,
}

impl AccountLock {
    pub fn acquire(root: &Path, network: &str, account: &str) -> Result<Self, StoreError> {
        let network = network.trim().to_ascii_lowercase();
        let account = account.trim().to_ascii_lowercase();
        if !root.is_absolute() || network.is_empty() || account.is_empty() {
            return Err(StoreError::Invalid);
        }
        let key = digest(&[network.as_bytes(), account.as_bytes()]);
        let name = format!("{:x}.lock", sha2::digest::Output::<Sha256>::from(key));
        fs::create_dir_all(root)?;
        // Never unlink a lock file: two contenders could then lock different files.
        let mut options = File::options();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0x01 | 0x02); // FILE_SHARE_READ | FILE_SHARE_WRITE, deny delete
        }
        let file = options.open(root.join(name))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(TryLockError::WouldBlock) => Err(StoreError::Locked),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

pub struct Store {
    db: Connection,
    scope: String,
    data_version: i64,
}

const VERSION: i64 = 1;
const SCHEMA: &str = "
    CREATE TABLE head (
        id INTEGER PRIMARY KEY CHECK(id = 1), scope TEXT NOT NULL,
        seq INTEGER NOT NULL CHECK(seq >= 0), at INTEGER NOT NULL,
        kind TEXT NOT NULL, state BLOB NOT NULL, digest BLOB NOT NULL
    ) STRICT;
    CREATE TABLE snapshots (
        seq INTEGER PRIMARY KEY CHECK(seq > 0), snapshot BLOB NOT NULL, digest BLOB NOT NULL
    ) STRICT;";

fn snapshot_hash(scope: &str, seq: u64, snapshot: &[u8]) -> [u8; 32] {
    digest(&[
        b"snapshot/1",
        scope.as_bytes(),
        &seq.to_be_bytes(),
        snapshot,
    ])
}

fn head_hash(at: i64, kind: &str, state: &[u8], snapshot_digest: &[u8]) -> [u8; 32] {
    digest(&[
        b"head/1",
        &at.to_be_bytes(),
        kind.as_bytes(),
        state,
        snapshot_digest,
    ])
}

fn head_seq(db: &Connection, scope: &str) -> Result<u64, StoreError> {
    if db
        .prepare_cached("PRAGMA user_version")?
        .query_row([], |r| r.get::<_, i64>(0))?
        != VERSION
    {
        return Err(StoreError::Version);
    }
    let (owner, seq, last): (String, i64, i64) = db
        .prepare_cached(
            "SELECT scope, seq, (SELECT coalesce(max(seq), 0) FROM snapshots) FROM head WHERE id=1",
        )?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    if owner != scope {
        return Err(StoreError::Scope);
    }
    if seq != last {
        return Err(StoreError::Corrupt);
    }
    u64::try_from(seq).map_err(|_| StoreError::Corrupt)
}

fn read_head(db: &Connection, scope: &str) -> Result<Option<Record>, StoreError> {
    let seq = head_seq(db, scope)?;
    let (record, stored, public_digest) = db
        .prepare_cached(
            "SELECT h.at, h.kind, h.state, h.digest, coalesce(s.snapshot, x''), s.digest
         FROM head h LEFT JOIN snapshots s ON s.seq=h.seq WHERE h.id=1",
        )?
        .query_row([], |r| {
            Ok((
                Record {
                    seq,
                    at: r.get(0)?,
                    kind: r.get(1)?,
                    state: r.get(2)?,
                    snapshot: r.get(4)?,
                },
                r.get::<_, Vec<u8>>(3)?,
                r.get::<_, Option<Vec<u8>>>(5)?,
            ))
        })?;
    let public = snapshot_hash(scope, seq, &record.snapshot);
    if public_digest.as_deref() != (seq != 0).then_some(public.as_slice())
        || stored != head_hash(record.at, &record.kind, &record.state, &public)
    {
        return Err(StoreError::Corrupt);
    }
    Ok((seq != 0).then_some(record))
}

// Stream the complete history on recovery; normal reads touch only the requested range.
fn scan(
    db: &Connection,
    scope: &str,
    first: u64,
    last: u64,
    mut visit: impl FnMut(u64, &[u8]),
) -> Result<(), StoreError> {
    let mut stmt = db.prepare_cached(
        "SELECT seq, snapshot, digest FROM snapshots WHERE seq BETWEEN ?1 AND ?2 ORDER BY seq",
    )?;
    // Both endpoints are bounded by the SQLite head sequence.
    let mut rows = stmt.query([first as i64, last as i64])?;
    for seq in first..=last {
        let row = rows.next()?.ok_or(StoreError::Corrupt)?;
        let snapshot = row.get_ref(1)?.as_blob().map_err(|_| StoreError::Corrupt)?;
        if row.get::<_, i64>(0)? != seq as i64
            || row.get_ref(2)?.as_blob().map_err(|_| StoreError::Corrupt)?
                != snapshot_hash(scope, seq, snapshot)
        {
            return Err(StoreError::Corrupt);
        }
        visit(seq, snapshot);
    }
    Ok(())
}

fn verify(db: &Connection, scope: &str, last: u64) -> Result<(), StoreError> {
    let result: String = db.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))?;
    if result != "ok" {
        return Err(StoreError::Corrupt);
    }
    scan(db, scope, 1, last, |_, _| {})
}

impl Store {
    pub const MAX_SNAPSHOT_BATCH: usize = 160;

    pub fn open(path: &Path, scope: &str) -> Result<Self, StoreError> {
        if scope.trim().is_empty() || path.as_os_str().is_empty() || path == Path::new(":memory:") {
            return Err(StoreError::Invalid);
        }
        // Only the process that created the file may initialize a new ledger.
        // Existing empty or unrecognized files can be evidence of data loss.
        if !path.try_exists()? {
            for suffix in ["-wal", "-shm", "-journal"] {
                let mut sidecar = path.as_os_str().to_owned();
                sidecar.push(suffix);
                if Path::new(&sidecar).try_exists()? {
                    return Err(StoreError::Corrupt);
                }
            }
        }
        let fresh = match File::create_new(path) {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
            Err(e) => return Err(e.into()),
        };
        let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        if !fresh && db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? != VERSION
        {
            return Err(StoreError::Version);
        }
        let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        db.pragma_update(None, "synchronous", "FULL")?;
        if mode != "wal" || db.pragma_query_value(None, "synchronous", |r| r.get::<_, i64>(0))? != 2
        {
            return Err(StoreError::Durability);
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if fresh {
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "user_version", VERSION)?;
            let hash = head_hash(0, "", &[], &snapshot_hash(scope, 0, &[]));
            tx.execute(
                "INSERT INTO head VALUES(1, ?1, 0, 0, '', x'', ?2)",
                params![scope, hash],
            )?;
        }
        let seq = read_head(&tx, scope)?.map_or(0, |r| r.seq);
        verify(&tx, scope, seq)?;
        let data_version = tx.pragma_query_value(None, "data_version", |r| r.get(0))?;
        tx.commit()?;
        Ok(Self {
            db,
            scope: scope.to_owned(),
            data_version,
        })
    }

    pub fn commit(
        &mut self,
        expected: u64,
        at: i64,
        kind: &str,
        state: &[u8],
        snapshot: &[u8],
    ) -> Result<u64, StoreError> {
        self.commit_snapshots(expected, at, kind, state, &[snapshot])
    }

    /// Atomically import a bounded sequence of offline snapshots. Nothing in the
    /// batch may have external effects or be published before commit returns.
    pub fn commit_snapshots(
        &mut self,
        expected: u64,
        at: i64,
        kind: &str,
        state: &[u8],
        snapshots: &[&[u8]],
    ) -> Result<u64, StoreError> {
        if !(1..=Self::MAX_SNAPSHOT_BATCH).contains(&snapshots.len()) {
            return Err(StoreError::Invalid);
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let actual = read_head(&tx, &self.scope)?.map_or(0, |r| r.seq);
        if expected != actual {
            return Err(StoreError::Conflict { expected, actual });
        }
        let version: i64 = tx.pragma_query_value(None, "data_version", |r| r.get(0))?;
        // PRAGMA data_version changes for commits by other connections only.
        if version != self.data_version {
            verify(&tx, &self.scope, actual)?;
        }
        let mut seq = actual;
        let mut public = [0; 32];
        {
            let mut statement = tx.prepare_cached("INSERT INTO snapshots VALUES(?1, ?2, ?3)")?;
            for snapshot in snapshots {
                seq += 1;
                let n = i64::try_from(seq).map_err(|_| StoreError::Exhausted)?;
                public = snapshot_hash(&self.scope, seq, snapshot);
                if statement.execute(params![n, snapshot, public])? != 1 {
                    return Err(StoreError::Corrupt);
                }
            }
        }
        let next = i64::try_from(seq).map_err(|_| StoreError::Exhausted)?;
        let private = head_hash(at, kind, state, &public);
        if tx.execute(
            "UPDATE head SET seq=?1, at=?2, kind=?3, state=?4, digest=?5 WHERE id=1 AND seq=?6",
            params![next, at, kind, state, private, actual as i64],
        )? != 1
        {
            return Err(StoreError::Corrupt);
        }
        tx.commit()?;
        self.data_version = version;
        Ok(seq)
    }

    pub fn latest(&self) -> Result<Option<Record>, StoreError> {
        let tx = self.db.unchecked_transaction()?;
        let record = read_head(&tx, &self.scope)?;
        tx.commit()?;
        Ok(record)
    }

    pub fn snapshot(&self, seq: u64) -> Result<Option<Vec<u8>>, StoreError> {
        let tx = self.db.unchecked_transaction()?;
        let mut result = None;
        if (1..=head_seq(&tx, &self.scope)?).contains(&seq) {
            scan(&tx, &self.scope, seq, seq, |_, data| {
                result = Some(data.to_vec())
            })?;
        }
        tx.commit()?;
        Ok(result)
    }

    /// At most `limit` newest snapshots strictly below `before`, in ascending order.
    pub fn history(&self, before: u64, limit: usize) -> Result<Vec<(u64, Vec<u8>)>, StoreError> {
        let tx = self.db.unchecked_transaction()?;
        let last = head_seq(&tx, &self.scope)?.min(before.saturating_sub(1));
        let first = last.saturating_sub(limit as u64) + 1;
        let mut result = Vec::new();
        if first <= last {
            scan(&tx, &self.scope, first, last, |seq, data| {
                result.push((seq, data.to_vec()))
            })?;
        }
        tx.commit()?;
        Ok(result)
    }
}

/// Read-only connection with no method for fetching private checkpoints.
pub struct SnapshotReader(Store);

impl SnapshotReader {
    pub fn open(path: &Path, scope: &str) -> Result<Self, StoreError> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.pragma_update(None, "query_only", true)?;
        head_seq(&db, scope)?;
        Ok(Self(Store {
            db,
            scope: scope.into(),
            data_version: 0,
        }))
    }

    pub fn snapshot(&self, seq: u64) -> Result<Option<Vec<u8>>, StoreError> {
        self.0.snapshot(seq)
    }

    /// Changes when another connection commits. Compare values only on this
    /// reader, and sample before reading the data associated with a cache entry.
    pub fn data_version(&self) -> Result<i64, StoreError> {
        Ok(self
            .0
            .db
            .prepare_cached("PRAGMA data_version")?
            .query_row([], |r| r.get(0))?)
    }

    pub fn history(&self, before: u64, limit: usize) -> Result<Vec<(u64, Vec<u8>)>, StoreError> {
        self.0.history(before, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join(format!(
                    "store-test-{}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::Relaxed)
                ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> PathBuf {
            self.0.join("test.db")
        }

        fn open(&self) -> Store {
            Store::open(&self.path(), "offline").unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn restart_and_page_public_history() {
        let dir = Fixture::new();
        let mut store = dir.open();
        assert_eq!(store.latest().unwrap(), None);
        assert!(store.history(u64::MAX, 10).unwrap().is_empty());
        for i in 1..=4 {
            assert_eq!(
                store
                    .commit(i - 1, 42, "fill", b"private", &[i as u8])
                    .unwrap(),
                i
            );
        }
        drop(store);
        let store = dir.open();
        assert_eq!(
            store.latest().unwrap(),
            Some(Record {
                seq: 4,
                at: 42,
                kind: "fill".into(),
                state: b"private".to_vec(),
                snapshot: vec![4],
            })
        );
        assert_eq!(store.snapshot(1).unwrap(), Some(vec![1]));
        assert_eq!(store.snapshot(0).unwrap(), None);
        assert_eq!(store.snapshot(u64::MAX).unwrap(), None);
        assert_eq!(store.history(4, 2).unwrap(), [(2, vec![2]), (3, vec![3])]);
        assert_eq!(store.history(u64::MAX, 1).unwrap(), [(4, vec![4])]);
        assert!(store.history(0, usize::MAX).unwrap().is_empty());
        assert!(store.history(4, 0).unwrap().is_empty());
    }

    #[test]
    fn batch_limit_does_not_truncate_committed_history() {
        let dir = Fixture::new();
        let mut store = dir.open();
        let limit = Store::MAX_SNAPSHOT_BATCH;
        let rows = vec![b"frame".as_slice(); limit + 1];
        for invalid in [&rows[..0], &rows[..]] {
            assert!(matches!(
                store.commit_snapshots(0, 1, "close", b"bad", invalid),
                Err(StoreError::Invalid)
            ));
        }
        assert!(store.latest().unwrap().is_none());
        let end = store
            .commit_snapshots(0, 1, "close", b"first", &rows[..limit])
            .unwrap();
        assert_eq!(end, limit as u64);
        store.commit(end, 2, "close", b"next", b"last").unwrap();
        drop(store);
        let reader = SnapshotReader::open(&dir.path(), "offline").unwrap();
        let history = reader.history(u64::MAX, limit + 1).unwrap();
        assert_eq!(history.len(), limit + 1);
        assert_eq!(history[0], (1, b"frame".to_vec()));
        assert_eq!(history[limit], (end + 1, b"last".to_vec()));
    }

    #[test]
    fn bootstrap_rolls_back_every_frame_on_mid_batch_disk_full() {
        let dir = Fixture::new();
        let mut db = dir.open();
        db.db.execute_batch("PRAGMA max_page_count=1").unwrap();
        let big = vec![1; 256 * 1024];
        assert!(
            matches!(db.commit_snapshots(0,2,"close",b"final",&[b"first",&big]),Err(StoreError::Sql(ref e)) if e.sqlite_error_code()==Some(rusqlite::ErrorCode::DiskFull))
        );
        drop(db);
        let mut db = dir.open();
        assert!(db.latest().unwrap().is_none());
        assert_eq!(db.snapshot(1).unwrap(), None);
        assert_eq!(
            db.commit_snapshots(0, 2, "close", b"final", &[b"first", b"last"])
                .unwrap(),
            2
        );
        assert_eq!(db.snapshot(1).unwrap().unwrap(), b"first");
        assert_eq!(db.latest().unwrap().unwrap().snapshot, b"last");
    }

    #[test]
    fn another_writer_cannot_overwrite_committed_state() {
        let dir = Fixture::new();
        let mut a = dir.open();
        let mut b = dir.open();
        a.commit(0, 1, "intent", b"held", b"open").unwrap();
        assert!(matches!(
            b.commit(0, 2, "stale", b"", b""),
            Err(StoreError::Conflict {
                expected: 0,
                actual: 1
            })
        ));
        assert_eq!(b.latest().unwrap().unwrap().state, b"held");
        assert_eq!(b.commit(1, 3, "ack", b"held", b"seen").unwrap(), 2);
        assert_eq!(a.latest().unwrap().unwrap().seq, 2);
    }

    #[test]
    fn public_reader_observes_commits_and_external_history_changes() {
        let dir = Fixture::new();
        let mut store = dir.open();
        store.commit(0, 1, "close", b"private", b"first").unwrap();
        let reader = SnapshotReader::open(&dir.path(), "offline").unwrap();
        let first = reader.data_version().unwrap();
        assert_eq!(reader.snapshot(1).unwrap().unwrap(), b"first");
        assert_eq!(reader.data_version().unwrap(), first);
        store.commit(1, 2, "close", b"private", b"second").unwrap();
        let second = reader.data_version().unwrap();
        assert_ne!(second, first);
        assert_eq!(reader.snapshot(2).unwrap().unwrap(), b"second");
        Connection::open(dir.path())
            .unwrap()
            .execute_batch("UPDATE snapshots SET snapshot=x'00' WHERE seq=1")
            .unwrap();
        assert_ne!(reader.data_version().unwrap(), second);
        assert!(reader.history(u64::MAX, 2).is_err());
    }

    #[test]
    fn sqlite_full_rolls_back_snapshot_and_checkpoint() {
        let dir = Fixture::new();
        let mut store = dir.open();
        store.commit(0, 1, "intent", b"held", b"open").unwrap();
        let old = store.latest().unwrap();
        // The small snapshot fits on its existing page. The checkpoint needs new pages.
        store.db.execute_batch("PRAGMA max_page_count=1").unwrap();
        let err = store
            .commit(1, 2, "ack", &vec![1; 256 * 1024], b"seen")
            .unwrap_err();
        assert!(
            matches!(err, StoreError::Sql(ref e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull)),
            "{err}"
        );
        drop(store);
        let store = dir.open();
        assert_eq!(store.latest().unwrap(), old);
        assert_eq!(store.snapshot(2).unwrap(), None);
    }

    #[test]
    fn rejects_foreign_scope_version_missing_head_and_damaged_files() {
        let dir = Fixture::new();
        let path = dir.path();
        let store = dir.open();
        assert!(matches!(
            Store::open(&path, "another"),
            Err(StoreError::Scope)
        ));
        store.db.execute_batch("PRAGMA user_version=99").unwrap();
        assert!(matches!(
            Store::open(&path, "offline"),
            Err(StoreError::Version)
        ));
        store
            .db
            .execute_batch("PRAGMA user_version=1; DELETE FROM head")
            .unwrap();
        assert!(store.latest().is_err());
        drop(store);
        assert!(Store::open(&path, "offline").is_err());
        for bad in [b"not SQLite".as_slice(), b""] {
            fs::write(&path, bad).unwrap();
            assert!(Store::open(&path, "offline").is_err());
        }
        fs::write(dir.0.join("lost.db-wal"), b"orphan").unwrap();
        assert!(Store::open(&dir.0.join("lost.db"), "offline").is_err());
    }

    #[test]
    fn changed_bytes_or_history_gaps_stop_recovery_and_writes() {
        for sql in [
            "UPDATE head SET state=x'01'",
            "UPDATE head SET kind='other'",
            "UPDATE snapshots SET snapshot=x'02' WHERE seq=1",
            "UPDATE snapshots SET digest=x'00' WHERE seq=2",
            "DELETE FROM snapshots WHERE seq=1",
            "DELETE FROM snapshots WHERE seq=2",
        ] {
            let dir = Fixture::new();
            let mut store = dir.open();
            store.commit(0, 1, "a", b"x", b"first").unwrap();
            store.commit(1, 2, "b", b"y", b"second").unwrap();
            Connection::open(dir.path())
                .unwrap()
                .execute_batch(sql)
                .unwrap();
            assert!(store.commit(2, 3, "c", b"z", b"third").is_err(), "{sql}");
            if sql.contains("snapshots") {
                assert!(store.history(u64::MAX, 10).is_err());
            }
            if !sql.ends_with("seq=1") {
                assert!(store.latest().is_err());
            }
            drop(store);
            assert!(Store::open(&dir.path(), "offline").is_err(), "{sql}");
        }
    }

    #[test]
    fn account_lock_is_scoped_and_reusable_without_unlinking() {
        let dir = Fixture::new();
        let acquire = |net, id| AccountLock::acquire(&dir.0, net, id);
        let guard = acquire("Testnet", "0xAbC").unwrap();
        assert!(matches!(
            acquire("testnet", " 0xabc "),
            Err(StoreError::Locked)
        ));
        assert!(acquire("mainnet", "0xabc").is_ok());
        assert!(acquire("testnet", "other").is_ok());
        assert!(AccountLock::acquire(Path::new("."), "testnet", "0xabc").is_err());
        drop(guard);
        assert!(acquire("testnet", "0xabc").is_ok());
    }
}
