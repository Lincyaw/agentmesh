use super::*;

const WAKE_INTERVAL_MS: i64 = 5_000;
const DISPATCH_TIMEOUT_MS: i64 = 30_000;

pub(super) fn initialize(conn: &Connection) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS reminders(
        session TEXT PRIMARY KEY, thread TEXT UNIQUE, paused INTEGER NOT NULL DEFAULT 0,
        last_attempt INTEGER NOT NULL DEFAULT 0);
        INSERT OR IGNORE INTO reminders(session,thread)
        SELECT id,lower(json_extract(wake,'$.thread')) FROM sessions
        WHERE json_extract(wake,'$.kind')='codex' ORDER BY seen DESC,rowid DESC;
        UPDATE sessions SET wake=NULL WHERE json_extract(wake,'$.kind')='codex'
        AND NOT EXISTS (SELECT 1 FROM reminders WHERE session=sessions.id AND thread=lower(json_extract(sessions.wake,'$.thread')));")?;
    for (table, column, definition) in [
        ("inbox", "wake_limit", "INTEGER NOT NULL DEFAULT 4"),
        ("inbox", "retry_at", "INTEGER NOT NULL DEFAULT 0"),
        ("inbox", "attempts", "INTEGER NOT NULL DEFAULT 0"),
        ("inbox", "last_read", "INTEGER"),
        ("inbox", "subscription_id", "TEXT"),
        ("inbox", "task", "TEXT"),
        ("event_subscriptions", "subscription_id", "TEXT"),
    ] {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)",
            params![table, column],
            |r| r.get(0),
        )?;
        if !exists {
            tx.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN {column} {definition}"
            ))?;
            // Apply once. Mail already stored at upgrade stays available for manual reads.
            if column == "wake_limit" {
                tx.execute("UPDATE inbox SET wake_limit=0 WHERE ack=0", [])?;
            }
        }
    }
    tx.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS subscription_ids ON event_subscriptions(subscription_id);
        CREATE INDEX IF NOT EXISTS pending_subscription ON inbox(recipient,subscription_id) WHERE ack=0;
        CREATE INDEX IF NOT EXISTS due_inbox ON inbox(recipient,retry_at) WHERE ack=0;")?;
    // One oldest eligible row owns the retry budget for the entire session.
    // A submitted or in-flight reminder blocks even messages arriving later.
    tx.execute_batch(
        "CREATE TEMP VIEW IF NOT EXISTS wake_candidates AS
         SELECT i.rowid AS seq,i.recipient,i.id,i.received,i.retry_at,g.total,
                CASE WHEN g.same_task THEN i.task END AS task
         FROM inbox i JOIN (
             SELECT recipient,min(rowid) AS first,count(*) AS total,
                    count(task)=count(*) AND min(json_extract(task,'$.id'))=max(json_extract(task,'$.id')) AS same_task
             FROM inbox WHERE ack=0 AND last_read IS NULL AND wake_limit>0
               AND (attempts<wake_limit OR native IN ('submitted','dispatching'))
             GROUP BY recipient
             HAVING count(*) FILTER (WHERE native IN ('submitted','dispatching'))=0
         ) g ON i.rowid=g.first;",
    )?;
    recover_dispatches(&tx, i64::MAX)?;
    // Older daemons may have added subscriptions since the previous start.
    tx.execute("UPDATE event_subscriptions SET subscription_id=lower(hex(randomblob(16))) WHERE subscription_id IS NULL",[])?;
    tx.commit()?;
    Ok(())
}

// A crash or timeout may follow a successful submission. Only one more attempt
// is allowed, even if that attempt fails or is interrupted again.
fn recover_dispatches(conn: &Connection, cutoff: i64) -> Result<()> {
    let recovered = conn
        .prepare(
            "UPDATE inbox SET native='uncertain',wake_limit=min(wake_limit,attempts+1)
         WHERE native='dispatching' AND retry_at<=?
         RETURNING recipient,attempts>=wake_limit AND wake_limit>0 AND ack=0 AND last_read IS NULL",
        )?
        .query_map([cutoff], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, exhausted) in recovered {
        if exhausted {
            cover_pending(conn, &id)?;
        }
    }
    Ok(())
}

pub(crate) struct WakeBatch {
    pub session: String,
    pub target: WakeTarget,
    pub message: String,
    pub total: i64,
    pub preview: Option<String>,
    pub task: Option<Value>,
}

impl Store {
    pub fn bind(&mut self, id: &str, target: WakeTarget) -> Result<()> {
        let tx = self.conn.transaction()?;
        if let WakeTarget::Codex { thread, .. } = &target {
            let thread = uuid::Uuid::parse_str(thread)?.to_string();
            ensure!(tx.execute("INSERT INTO reminders(session,thread) VALUES(?,?) ON CONFLICT(session)
                DO UPDATE SET thread=excluded.thread WHERE thread IS NULL OR thread=excluded.thread",params![id,thread])?==1,
                "session already belongs to another thread");
        }
        ensure!(
            tx.execute(
                "UPDATE sessions SET wake=? WHERE id=? AND seen>?",
                params![serde_json::to_string(&target)?, id, now() - LEASE_MS]
            )? == 1,
            "no live session with that ID"
        );
        tx.commit()?;
        Ok(())
    }

    pub fn reminders(&mut self, id: &str, paused: bool) -> Result<Value> {
        self.validate_recipient(&format!("{}/{}", self.node, id))?;
        self.conn.execute("INSERT INTO reminders(session,paused) VALUES(?,?) ON CONFLICT(session) DO UPDATE SET paused=excluded.paused",params![id,paused])?;
        Ok(json!({"session":id,"paused":paused}))
    }

    #[cfg(test)]
    pub fn resolve_thread(&self, thread: &str) -> Result<Value> {
        let thread = uuid::Uuid::parse_str(thread)?.to_string();
        let id:String=self.conn.query_row("SELECT s.id FROM sessions s JOIN reminders r ON s.id=r.session WHERE r.thread=? AND s.seen>? AND s.wake IS NOT NULL",params![thread,now()-LEASE_MS],|r|r.get(0)).context("no live binding for CODEX_THREAD_ID; run agentmesh whoami")?;
        Ok(json!(id))
    }

    pub fn inspect(&self, session: Option<String>) -> Result<Value> {
        let mut stmt=self.conn.prepare("SELECT s.id,s.name,s.harness,s.seen,s.wake IS NOT NULL,r.thread,coalesce(r.paused,0),r.last_attempt,
            count(i.id),count(i.id) FILTER(WHERE i.native IS NULL AND i.last_read IS NULL AND i.attempts<i.wake_limit),count(i.id) FILTER(WHERE i.native='submitted'),
            count(i.id) FILTER(WHERE i.native='uncertain'),count(i.id) FILTER(WHERE i.native='unavailable'),
            min(i.received),max(i.last_read),(SELECT min(retry_at) FROM wake_candidates WHERE recipient=s.id),count(i.id) FILTER(WHERE i.native='dispatching'),
            (SELECT json_group_array(topic) FROM event_subscriptions WHERE session=s.id),s.persistent,
            count(*) FILTER(WHERE i.native='submitted' AND i.last_read IS NULL AND i.wake_limit>0)>0
            FROM routes s LEFT JOIN reminders r ON r.session=s.id LEFT JOIN inbox i ON i.recipient=s.id AND i.ack=0
            WHERE (?1 IS NULL OR s.id=?1) GROUP BY s.id
            HAVING ?1 IS NOT NULL OR s.persistent OR s.seen>?2 OR count(i.id)>0 OR EXISTS(SELECT 1 FROM event_subscriptions WHERE session=s.id)
            ORDER BY s.seen DESC LIMIT 201")?;
        let cutoff = now() - LEASE_MS;
        let mut rows = stmt.query(params![session, cutoff])?;
        let mut result = vec![];
        let mut bytes = 0;
        let mut truncated = false;
        while let Some(r) = rows.next()? {
            let online = r.get::<_, bool>(18)? || r.get::<_, i64>(3)? > cutoff;
            let attached = r.get::<_, bool>(4)?;
            let paused = r.get::<_, bool>(6)?;
            let topics: Value = serde_json::from_str(&r.get::<_, String>(17)?)?;
            let last = r.get::<_, Option<i64>>(7)?.filter(|v| *v > 0);
            let next = r.get::<_, Option<i64>>(15)?.map(|v| {
                v.max(last.unwrap_or_default() + WAKE_INTERVAL_MS)
                    .max(now())
            });
            let row = json!({"session":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"harness":r.get::<_,String>(2)?,
                "online":online,"attached":attached,"thread":r.get::<_,Option<String>>(5)?,"paused":paused,"topics":topics,
                "stale_subscription":!online && topics.as_array().is_some_and(|t|!t.is_empty()),
                "pending":r.get::<_,i64>(8)?,"awaiting_read":r.get::<_,bool>(19)?,"waiting":if next.is_some(){r.get::<_,i64>(9)?}else{0},"submitted":r.get::<_,i64>(10)?,
                "uncertain":r.get::<_,i64>(11)?,"unavailable":r.get::<_,i64>(12)?,"dispatching":r.get::<_,i64>(16)?,
                "oldest_pending_ms":r.get::<_,Option<i64>>(13)?,"last_read_pending_ms":r.get::<_,Option<i64>>(14)?,
                "last_attempt_ms":last,"next_eligible_ms":if online && attached && !paused {next}else{None}});
            bytes += serde_json::to_vec(&row)?.len() + 1;
            if bytes > MAX_FRAME / 2 || result.len() == 200 {
                truncated = true;
                break;
            }
            result.push(row);
        }
        ensure!(
            session.is_none() || !result.is_empty(),
            "unknown local session UUID"
        );

        Ok(json!({"sessions":result,"truncated":truncated}))
    }

    pub fn claim_wake(&mut self, limit: usize) -> Result<Vec<WakeBatch>> {
        let tx = self.conn.transaction()?;
        let at = now();
        recover_dispatches(&tx, at)?;
        let sessions = tx
            .prepare(
                "SELECT s.id,s.wake,i.seq,i.id,i.total,i.task
             FROM wake_candidates i JOIN routes s ON s.id=i.recipient
             LEFT JOIN reminders r ON r.session=s.id
             WHERE (s.persistent OR s.seen>?) AND s.wake IS NOT NULL
               AND coalesce(r.paused,0)=0 AND coalesce(r.last_attempt,0)<=? AND i.retry_at<=?
             ORDER BY coalesce(r.last_attempt,0),i.received LIMIT ?",
            )?
            .query_map(
                params![at - LEASE_MS, at - WAKE_INTERVAL_MS, at, limit as i64],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut batches = vec![];
        for (id, target, seq, msg, total, task) in sessions {
            tx.execute("UPDATE inbox SET native='dispatching',attempts=attempts+1,retry_at=? WHERE rowid=?",
                params![at+DISPATCH_TIMEOUT_MS,seq])?;
            tx.execute("INSERT INTO reminders(session,last_attempt) VALUES(?,?) ON CONFLICT(session) DO UPDATE SET last_attempt=excluded.last_attempt",params![id,at])?;
            // Inline only short, direct, locally authored CLI messages. Remote
            // payloads and events stay out of the native command arguments.
            let preview = if total == 1 && task.is_none() {
                let raw:Option<String>=tx.query_row(
                    "SELECT i.body FROM inbox i JOIN native_sessions n ON i.recipient=n.id
                     WHERE i.recipient=? AND i.id=? AND i.sender=? AND i.subscription_id IS NULL
                     AND EXISTS(SELECT 1 FROM native_sessions src WHERE json_extract(i.body,'$.from')=?3||'/'||src.id)",
                    params![id,msg,self.node],|r|r.get(0)).optional()?;
                if let Some(raw) = raw {
                    let m: Message = serde_json::from_str(&raw)?;
                    (m.body.len() <= 1024 && !m.conversation.starts_with("group:"))
                        .then(|| json!({"from":m.from,"body":m.body}).to_string())
                } else {
                    None
                }
            } else {
                None
            };
            batches.push(WakeBatch {
                session: id,
                target: serde_json::from_str(&target)?,
                message: msg,
                total,
                preview,
                task: task.as_deref().map(serde_json::from_str).transpose()?,
            });
        }
        tx.commit()?;
        Ok(batches)
    }

    pub fn finish_wake(&mut self, id: &str, message: &str, outcome: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        // The limit only decreases. A later failure cannot renew an uncertain retry.
        let (remaining, delay) = match outcome {
            "submitted" => (0, 0),
            "uncertain" => (1, 60_000),
            "unavailable" => (3, 15_000),
            _ => anyhow::bail!("unknown reminder outcome"),
        };
        let exhausted = tx
            .query_row(
                "UPDATE inbox SET native=?, wake_limit=min(wake_limit,attempts+?),
                    retry_at=?+?*(1<<min(attempts-1,2))
             WHERE recipient=? AND id=? AND native='dispatching'
             RETURNING attempts>=wake_limit AND wake_limit>0 AND ack=0 AND last_read IS NULL",
                params![outcome, remaining, now(), delay, id, message],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false);
        // Other messages in this burst must not each restart exhausted retries.
        if exhausted && outcome != "submitted" {
            cover_pending(&tx, id)?;
        }
        tx.commit()?;
        Ok(())
    }
}

// Keep read/ack state independent from notification coverage. A partial read
// re-arms only future arrivals. Existing rows remain available through inbox.
fn cover_pending(conn: &Connection, id: &str) -> Result<()> {
    conn.execute(
        "UPDATE inbox SET wake_limit=0 WHERE recipient=? AND ack=0 AND last_read IS NULL AND wake_limit>0",
        [id],
    )?;
    Ok(())
}

pub(super) fn consume_reminder(conn: &Connection, id: &str, ids: &str) -> Result<()> {
    let covered: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM inbox WHERE recipient=?1 AND id IN (SELECT value FROM json_each(?2)) AND ack=0
            AND last_read IS NULL AND wake_limit>0)
         AND EXISTS(SELECT 1 FROM inbox WHERE recipient=?1 AND ack=0 AND last_read IS NULL
            AND wake_limit>0 AND native IN ('submitted','dispatching'))",
        params![id, ids],
        |r| r.get(0),
    )?;
    if covered {
        cover_pending(conn, id)?;
    }
    Ok(())
}
