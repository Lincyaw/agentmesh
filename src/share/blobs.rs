//! Staging and publication share one transaction boundary. Names are metadata, never paths.
use super::{ApiResult, CONFLICT, INVALID, LARGE};
use hyper::body::Bytes;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

pub(super) const CHUNK: usize = 4 * 1024 * 1024;
const MAX_FILES: i64 = 256;

#[derive(Serialize, Deserialize)]
pub(super) struct File {
    pub id: String,
    pub name: String,
    pub size: i64,
}

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

pub(super) fn offset(db: &Connection, id: &str) -> ApiResult<i64> {
    if !valid_id(id) {
        return Err(INVALID);
    }
    let size = db
        .query_row(
            "SELECT size,item IS NULL FROM blobs WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get::<_, bool>(1)?)),
        )
        .optional()?;
    match size {
        None => Ok(0),
        Some((size, true)) => Ok(size),
        Some((_, false)) => Err(CONFLICT),
    }
}

pub(super) fn append(
    db: &mut Connection,
    id: &str,
    start: i64,
    body: Bytes,
    quota: i64,
) -> ApiResult<i64> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if offset(&tx, id)? != start {
        return Err(CONFLICT);
    }
    let used: i64 = tx.query_row("SELECT coalesce(sum(size),0) FROM blobs", [], |r| r.get(0))?;
    let len = body.len() as i64;
    if used + len > quota {
        return Err(LARGE);
    }
    tx.execute(
        "INSERT INTO blobs(id,size,touched) VALUES(?1,?2,unixepoch())
         ON CONFLICT(id) DO UPDATE SET size=excluded.size,touched=excluded.touched",
        params![id, start + len],
    )?;
    if len > 0 {
        tx.execute(
            "INSERT INTO chunks(blob,start,data) VALUES(?1,?2,?3)",
            params![id, start, body.as_ref()],
        )?;
    }
    tx.commit()?;
    Ok(start + len)
}

pub(super) fn attach(db: &Connection, item: &str, files: &[File]) -> ApiResult<()> {
    let existing: i64 = db.query_row("SELECT count(*) FROM blobs WHERE item=?1", [item], |r| {
        r.get(0)
    })?;
    if files.is_empty() || files.len() as i64 + existing > MAX_FILES {
        return Err(INVALID);
    }
    for file in files {
        if file.name.trim().is_empty()
            || file.name.len() > 255
            || file.name == "."
            || file.name == ".."
            || file.name.contains(['/', '\\'])
            || file.name.chars().any(char::is_control)
            || !valid_id(&file.id)
            || file.size < 0
        {
            return Err(INVALID);
        }
        let n = db.execute(
            "UPDATE blobs SET item=?1,name=?2 WHERE id=?3 AND size=?4 AND item IS NULL",
            params![item, file.name, file.id, file.size],
        )?;
        if n != 1 {
            return Err(CONFLICT);
        }
    }
    Ok(())
}

pub(super) fn list(db: &Connection, item: &str) -> ApiResult<Vec<File>> {
    let mut stmt = db.prepare("SELECT id,name,size FROM blobs WHERE item=?1 ORDER BY rowid")?;
    let files = stmt.query_map([item], |r| {
        Ok(File {
            id: r.get(0)?,
            name: r.get(1)?,
            size: r.get(2)?,
        })
    })?;
    Ok(files.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn chunk(db: &Connection, item: &str, id: &str, start: i64) -> ApiResult<Bytes> {
    Ok(Bytes::from(db.query_row(
        "SELECT data FROM chunks JOIN blobs ON blob=blobs.id
         WHERE blob=?1 AND start=?2 AND item=?3",
        params![id, start, item],
        |r| r.get::<_, Vec<u8>>(0),
    )?))
}
