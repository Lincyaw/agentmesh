use super::{
    ApiResult, CONFLICT, DENIED, INVALID, LARGE, MISSING,
    auth::{self, Credentials, Leases},
    blobs::{self, File},
};
use http::{HeaderValue, StatusCode};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;

pub(super) const TEXT_LIMIT: usize = 1024 * 1024;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Create {
    kind: String,
    content: String,
    title: String,
    files: Vec<File>,
    ttl: Option<u64>,
    slug: Option<String>,
    password: String,
    max_views: u32,
    pickup: bool,
}

#[derive(Deserialize)]
pub(super) struct Edit {
    #[serde(flatten)]
    auth: Credentials,
    revision: i64,
    request_id: Option<String>,
    content: Option<String>,
    #[serde(default)]
    files: Vec<File>,
}

pub(super) fn valid_slug(id: &str) -> bool {
    (4..=48).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        && !(id.len() == 6 && id.bytes().all(|c| c.is_ascii_digit()))
        && id != "direct"
}

fn destination(value: &str) -> ApiResult<String> {
    let url = Url::parse(value.trim()).map_err(|_| INVALID)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.as_str().len() > 8192
        || HeaderValue::from_str(url.as_str()).is_err()
    {
        return Err(INVALID);
    }
    Ok(url.into())
}

fn pickup_code(db: &Connection) -> ApiResult<String> {
    for _ in 0..16 {
        let code = format!("{:06}", Uuid::new_v4().as_u128() % 1_000_000);
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM items WHERE code=?1)",
            [&code],
            |r| r.get(0),
        )? {
            return Ok(code);
        }
    }
    Err(super::BUSY)
}

pub(super) fn create(db: &mut Connection, mut input: Create) -> ApiResult<Value> {
    let ttl = input.ttl.unwrap_or(86400);
    let id = input.slug.unwrap_or_else(|| auth::token()[..14].to_owned());
    if !valid_slug(&id)
        || !(60..=2_592_000).contains(&ttl)
        || input.title.len() > 256
        || (input.max_views > 0
            && !matches!(input.kind.as_str(), "url" | "text" | "files" | "sealed"))
        || (!input.files.is_empty() && !matches!(input.kind.as_str(), "files" | "folder"))
    {
        return Err(INVALID);
    }
    if input.content.len() > TEXT_LIMIT {
        return Err(LARGE);
    }
    match input.kind.as_str() {
        "url" => input.content = destination(&input.content)?,
        "sealed" if !input.content.is_empty() && !input.pickup && input.max_views == 1 => (),
        "text" if !input.content.is_empty() => (),
        "files" if !input.files.is_empty() => (),
        "note" | "clipboard" | "board" | "folder" | "inbox" => (),
        _ => return Err(INVALID),
    }
    let owner = auth::token();
    let generation = auth::digest(&owner);
    let hash = auth::password_hash(&input.password, &generation)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let code = input.pickup.then(|| pickup_code(&tx)).transpose()?;
    let expires = chrono::Utc::now().timestamp() + ttl as i64;
    tx.execute(
        "DELETE FROM items WHERE id=?1 AND expires<=unixepoch()",
        [&id],
    )?;
    if tx.execute(
        "INSERT INTO items(id,kind,title,content,owner,password,expires,code,code_until,max_views)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,unixepoch()+600,?9) ON CONFLICT(id) DO NOTHING",
        params![
            id,
            input.kind,
            input.title,
            input.content,
            generation,
            hash,
            expires,
            code,
            input.max_views
        ],
    )? == 0
    {
        return Err(super::Failure(StatusCode::CONFLICT, "Link already in use"));
    }
    if !input.files.is_empty() {
        blobs::attach(&tx, &id, &input.files)?;
    }
    tx.commit()?;
    Ok(
        json!({"id":id,"kind":input.kind,"owner":owner,"expires":expires,"code":code,
        "instance":auth::instance(&generation),"revision":1}),
    )
}

pub(super) fn pick(db: &Connection, code: &str) -> ApiResult<Value> {
    let id: String = db.query_row(
        "SELECT id FROM items WHERE code=?1 AND code_until>unixepoch() AND expires>unixepoch()
         AND (max_views=0 OR views<max_views)",
        [code],
        |r| r.get(0),
    )?;
    Ok(json!({"id":id}))
}

struct Item {
    kind: String,
    title: String,
    content: String,
    generation: Vec<u8>,
    hash: Option<Vec<u8>>,
    revision: i64,
    expires: i64,
    max_views: u32,
}

fn load(db: &Connection, id: &str) -> ApiResult<Item> {
    Ok(db.query_row(
        "SELECT kind,title,content,owner,password,revision,expires,max_views
         FROM items WHERE id=?1 AND expires>unixepoch()",
        [id],
        |r| {
            Ok(Item {
                kind: r.get(0)?,
                title: r.get(1)?,
                content: r.get(2)?,
                generation: r.get(3)?,
                hash: r.get(4)?,
                revision: r.get(5)?,
                expires: r.get(6)?,
                max_views: r.get(7)?,
            })
        },
    )?)
}

pub(super) fn metadata(db: &Connection, id: &str) -> ApiResult<Value> {
    Ok(db.query_row(
        "SELECT kind,password IS NOT NULL,max_views>0,expires,revision,views,
            CASE WHEN kind IN ('files','folder') THEN (SELECT count(*) FROM blobs WHERE item=?1) END,
            owner
         FROM items
         WHERE id=?1 AND expires>unixepoch() AND (max_views=0 OR views<max_views)",
        [id],
        |r| {
            Ok(
                json!({"id":id,"kind":r.get::<_,String>(0)?,"protected":r.get::<_,bool>(1)?,
            "limited":r.get::<_,bool>(2)?,"expires":r.get::<_,i64>(3)?,
            "revision":r.get::<_,i64>(4)?,"views":r.get::<_,i64>(5)?,
            "file_count":r.get::<_,Option<i64>>(6)?,"instance":auth::instance(&r.get::<_,Vec<u8>>(7)?)}),
            )
        },
    )?)
}

// Atomic check-and-increment, including for competing requests for a one-read item.
fn consume(db: &Connection, id: &str, item: &Item) -> ApiResult<i64> {
    Ok(db.query_row(
        "UPDATE items SET views=views+1 WHERE id=?1 AND owner=?2 AND revision=?3
         AND expires>unixepoch() AND (max_views=0 OR views<max_views) RETURNING views",
        params![id, item.generation, item.revision],
        |r| r.get(0),
    )?)
}

pub(super) fn redirect(db: &mut Connection, id: &str) -> ApiResult<Option<String>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let item = load(&tx, id)?;
    if item.kind != "url" || item.hash.is_some() {
        return Ok(None);
    }
    consume(&tx, id, &item)?;
    tx.commit()?;
    Ok(Some(item.content))
}

pub(super) enum Read {
    Open,
    Sync,
}

// Password verification is deliberately outside the write transaction. Both
// readers and editors must then check the generation inside their transaction.
fn authorize(db: &Connection, id: &str, auth: &Credentials) -> ApiResult<(Vec<u8>, bool)> {
    let (generation, hash): (Vec<u8>, Option<Vec<u8>>) = db.query_row(
        "SELECT owner,password FROM items WHERE id=?1 AND expires>unixepoch()",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let owner = auth.verify(&generation, hash.as_deref())?;
    Ok((generation, owner))
}

pub(super) fn open(
    db: &mut Connection,
    id: &str,
    auth: Credentials,
    leases: &Leases,
    mode: Read,
) -> ApiResult<Value> {
    let (generation, owner) = authorize(db, id, &auth)?;
    let tx = match mode {
        Read::Open => db.transaction_with_behavior(TransactionBehavior::Immediate)?,
        Read::Sync => db.transaction()?,
    };
    let item = load(&tx, id)?;
    if item.generation != generation {
        return Err(CONFLICT);
    }
    let views = match mode {
        Read::Open => consume(&tx, id, &item)?,
        Read::Sync
            if matches!(
                item.kind.as_str(),
                "note" | "clipboard" | "board" | "folder" | "inbox"
            ) =>
        {
            tx.query_row("SELECT views FROM items WHERE id=?1", [id], |r| r.get(0))?
        }
        Read::Sync => return Err(DENIED),
    };
    let (files, access) = if item.kind == "inbox" && !owner {
        (vec![], String::new())
    } else {
        (
            blobs::list(&tx, id)?,
            leases.issue(&item.generation, item.revision, item.expires),
        )
    };
    tx.commit()?;
    Ok(
        json!({"id":id,"kind":item.kind,"title":item.title,"content":item.content,
        "expires":item.expires,"revision":item.revision,"max_views":item.max_views,
        "views":views,"files":files,"access":access,"instance":auth::instance(&generation)}),
    )
}

pub(super) enum Download {
    Raw(String),
    File(File),
}

pub(super) fn download(
    db: &mut Connection,
    id: &str,
    file: Option<&str>,
    access: Option<&str>,
    leases: &Leases,
) -> ApiResult<Download> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let item = load(&tx, id)?;
    if let Some(ticket) = access {
        leases.check(ticket, &item.generation, item.revision)?;
    } else if item.hash.is_some() || item.kind == "inbox" || item.max_views != 0 {
        return Err(DENIED);
    } else {
        consume(&tx, id, &item)?;
    }
    let result = if let Some(blob) = file {
        Download::File(
            blobs::list(&tx, id)?
                .into_iter()
                .find(|f| f.id == blob)
                .ok_or(MISSING)?,
        )
    } else {
        Download::Raw(item.content)
    };
    tx.commit()?;
    Ok(result)
}

// Reserve the request ID in the same transaction as the append. A retry after
// a lost response must not append another message or rebind uploaded chunks.
fn reserve_append(db: &Connection, id: &str, edit: &Edit, next: i64) -> ApiResult<Option<i64>> {
    let key = edit
        .request_id
        .as_deref()
        .filter(|s| blobs::valid_id(s))
        .ok_or(INVALID)?;
    let payload = serde_json::to_string(&(&edit.content, &edit.files)).map_err(|_| INVALID)?;
    let fingerprint = auth::digest(&payload);
    let prior: Option<(Vec<u8>, i64)> = db
        .query_row(
            "SELECT fingerprint,revision FROM appends WHERE item=?1 AND request_id=?2",
            params![id, key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((previous, revision)) = prior {
        return if previous == fingerprint {
            Ok(Some(revision))
        } else {
            Err(CONFLICT)
        };
    }
    db.execute(
        "INSERT INTO appends(item,request_id,fingerprint,revision) VALUES(?1,?2,?3,?4)",
        params![id, key, fingerprint, next],
    )?;
    Ok(None)
}

pub(super) fn edit(db: &mut Connection, id: &str, edit: Edit) -> ApiResult<Value> {
    if edit.auth.instance.is_none() {
        return Err(CONFLICT);
    }
    let (generation, owner) = authorize(db, id, &edit.auth)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let item = load(&tx, id)?;
    if item.generation != generation {
        return Err(CONFLICT);
    }
    let next = item.revision + 1;
    if matches!(item.kind.as_str(), "board" | "folder" | "inbox") {
        if let Some(revision) = reserve_append(&tx, id, &edit, next)? {
            return Ok(json!({"revision":revision}));
        }
    } else if edit.revision != item.revision {
        return Err(CONFLICT);
    }
    let content = match (item.kind.as_str(), edit.content, edit.files.is_empty()) {
        ("note" | "clipboard", Some(value), true) => value,
        ("url", Some(value), true) if owner => destination(&value)?,
        ("board", Some(value), true) if !value.trim().is_empty() => {
            if item.content.is_empty() {
                value
            } else {
                format!("{}\n{}", item.content, value)
            }
        }
        ("folder" | "inbox", None, false) => {
            blobs::attach(&tx, id, &edit.files)?;
            item.content
        }
        _ => return Err(DENIED),
    };
    if content.len() > TEXT_LIMIT {
        return Err(LARGE);
    }
    if tx.execute(
        "UPDATE items SET content=?1,revision=revision+1
         WHERE id=?2 AND owner=?3 AND revision=?4 AND expires>unixepoch()",
        params![content, id, item.generation, item.revision],
    )? == 0
    {
        return Err(CONFLICT);
    }
    tx.commit()?;
    Ok(json!({"revision":next}))
}

pub(super) fn delete(db: &Connection, id: &str, auth: Credentials) -> ApiResult<Value> {
    if db.execute(
        "DELETE FROM items WHERE id=?1 AND owner=?2",
        params![id, auth::digest(&auth.owner)],
    )? == 0
    {
        return Err(DENIED);
    }
    Ok(json!({"id":id,"deleted":true}))
}
