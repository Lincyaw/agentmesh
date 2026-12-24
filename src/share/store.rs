use super::{ApiResult, INTERNAL};
use anyhow::Result;
use rusqlite::Connection;
use std::{path::PathBuf, time::Duration};

#[derive(Clone)]
pub(super) struct Store(PathBuf);

impl Store {
    pub fn open(dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let store = Self(dir.join("shares.sqlite3"));
        let db = store.connect()?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS items(
               id TEXT PRIMARY KEY, kind TEXT NOT NULL, title TEXT NOT NULL,
               content TEXT NOT NULL, owner BLOB NOT NULL, password BLOB,
               expires INTEGER NOT NULL, code TEXT UNIQUE, code_until INTEGER,
               max_views INTEGER NOT NULL, views INTEGER NOT NULL DEFAULT 0,
               revision INTEGER NOT NULL DEFAULT 1
             );
             CREATE INDEX IF NOT EXISTS expires ON items(expires);
             CREATE TABLE IF NOT EXISTS appends(
               item TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
               request_id TEXT NOT NULL, fingerprint BLOB NOT NULL, revision INTEGER NOT NULL,
               PRIMARY KEY(item,request_id)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS blobs(
               id TEXT PRIMARY KEY, item TEXT REFERENCES items(id) ON DELETE CASCADE,
               name TEXT, size INTEGER NOT NULL, touched INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS attachments ON blobs(item);
             CREATE TABLE IF NOT EXISTS chunks(
               blob TEXT NOT NULL REFERENCES blobs(id) ON DELETE CASCADE,
               start INTEGER NOT NULL, data BLOB NOT NULL,
               PRIMARY KEY(blob,start)
             );",
        )?;
        Ok(store)
    }

    fn connect(&self) -> rusqlite::Result<Connection> {
        let db = Connection::open(&self.0)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;
        Ok(db)
    }

    // SQLite work (including password checks and chunk I/O) stays off Tokio workers.
    pub async fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> ApiResult<T> + Send + 'static,
    ) -> ApiResult<T> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || f(&mut store.connect()?))
            .await
            .map_err(|_| INTERNAL)?
    }

    pub async fn collect(&self) -> ApiResult<()> {
        self.call(|db| {
            db.execute_batch(
                "DELETE FROM items WHERE expires<=unixepoch();
                 UPDATE items SET code=NULL WHERE code IS NOT NULL AND code_until<=unixepoch();
                 DELETE FROM blobs WHERE item IS NULL AND touched<=unixepoch()-86400;",
            )?;
            Ok(())
        })
        .await
    }
}
