//! Keep a consistent SQLite view without copying private data into the system temp directory.

use std::path::Path;

use rusqlite::{Connection, OpenFlags};

use crate::ImportError;

pub(crate) fn snapshot(source: &Path) -> Result<Connection, ImportError> {
    let db = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| ImportError::ReadFailed)?;
    // The first read pins the snapshot until the connection drops.
    db.execute_batch("PRAGMA temp_store = MEMORY; BEGIN;").map_err(|_| ImportError::ReadFailed)?;
    Ok(db)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_is_read_only_and_stable_across_wal_commits() {
        let dir = std::env::temp_dir().join(format!("t3-snapshot-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let source = dir.join("sample.sqlite");
        let db = Connection::open(&source).unwrap();
        db.execute_batch("pragma journal_mode=wal; create table t (a); insert into t values (1);")
            .unwrap();
        let snap = snapshot(&source).unwrap();
        let count =
            || snap.query_row("select count(*) from t", [], |row| row.get::<_, i64>(0)).unwrap();
        assert_eq!(count(), 1);
        db.execute_batch("insert into t values (2);").unwrap();
        assert_eq!(count(), 1);
        assert!(snap.execute_batch("delete from t;").is_err());
        drop(snap);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
