//! Session-owned tasks. A state transition and its notification share a transaction.
use super::*;
use crate::tasks::{MonitorSpec, cron};

pub(crate) struct MonitorEnd {
    pub status: &'static str,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub close_code: Option<u16>,
    pub error: Option<String>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

impl MonitorEnd {
    pub fn new(status: &'static str) -> Self {
        Self {
            status,
            exit_code: None,
            signal: None,
            close_code: None,
            error: None,
            stdout_truncated: false,
            stderr_truncated: false,
        }
    }

    pub fn failed(error: impl ToString) -> Self {
        Self {
            error: Some(error.to_string()),
            ..Self::new("failed")
        }
    }
}

// Only this local path can set inbox.task. Never fan out by topic, even if
// another session explicitly subscribes to the same monitor or cron ID.
fn notify(conn: &Connection, node: &str, session: &str, task: Value, body: String) -> Result<()> {
    let kind = task["kind"].as_str().context("missing task kind")?;
    let id = task["id"].as_str().context("missing task id")?;
    let message = Message {
        id: uuid::Uuid::new_v4().to_string(),
        from: format!("local-event:{node}"),
        to: format!("{node}/{session}"),
        body,
        conversation: format!("event:{kind}.{id}"),
        reply_to: None,
        sent_at: now(),
    };
    conn.execute(
        "INSERT INTO inbox(sender,id,recipient,body,received,task) VALUES(?,?,?,?,?,?)",
        params![
            node,
            message.id,
            session,
            serde_json::to_string(&message)?,
            message.sent_at,
            task.to_string()
        ],
    )?;
    Ok(())
}

impl Store {
    pub(super) fn initialize_tasks(&mut self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS monitors(
             id TEXT PRIMARY KEY, session TEXT NOT NULL, description TEXT NOT NULL, source TEXT NOT NULL,
             request_id TEXT, fingerprint TEXT NOT NULL, timeout_ms INTEGER, status TEXT NOT NULL,
             created INTEGER NOT NULL, finished INTEGER, events INTEGER NOT NULL DEFAULT 0,
             dropped INTEGER NOT NULL DEFAULT 0, result TEXT, UNIQUE(session,request_id));
             CREATE INDEX IF NOT EXISTS monitor_owner ON monitors(session,created);
             CREATE TABLE IF NOT EXISTS schedules(
             id TEXT PRIMARY KEY, session TEXT NOT NULL, cron TEXT NOT NULL, prompt TEXT NOT NULL,
             recurring INTEGER NOT NULL, created INTEGER NOT NULL, next_run INTEGER NOT NULL, expires INTEGER);
             CREATE INDEX IF NOT EXISTS schedule_due ON schedules(next_run);
             CREATE INDEX IF NOT EXISTS pending_task ON inbox(recipient,json_extract(task,'$.id'))
             WHERE ack=0 AND task IS NOT NULL;"
        )?;
        let interrupted = self
            .conn
            .prepare("SELECT id FROM monitors WHERE finished IS NULL")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in interrupted {
            self.monitor_end(
                &id,
                MonitorEnd {
                    error: Some("daemon restarted, monitor was not replayed".into()),
                    ..MonitorEnd::new("interrupted")
                },
            )?;
        }
        Ok(())
    }

    pub fn authorize_task(&self, lease: &ExecutionLease) -> Result<()> {
        self.authorize(&lease.id, &lease.execution)?;
        ensure!(
            self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM native_sessions WHERE id=? AND claimed=1)",
                [&lease.id],
                |r| r.get::<_, bool>(0)
            )?,
            "a native Codex or Claude session is required"
        );
        Ok(())
    }

    pub fn monitor_start(
        &self,
        lease: &ExecutionLease,
        spec: &MonitorSpec,
    ) -> Result<(Value, bool)> {
        self.authorize_task(lease)?;
        spec.validate()?;
        let fingerprint = crate::network::digest(&serde_json::to_string(spec)?);
        if let Some(request) = &spec.request_id
            && let Some((id, old)) = self
                .conn
                .query_row(
                    "SELECT id,fingerprint FROM monitors WHERE session=? AND request_id=?",
                    params![lease.id, request],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
        {
            ensure!(
                old == fingerprint,
                "request_id already used for different inputs"
            );
            return Ok((self.monitor_info(&lease.id, &id)?, false));
        }
        let active: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM monitors WHERE finished IS NULL",
            [],
            |r| r.get(0),
        )?;
        ensure!(
            active < 8,
            "eight monitors already running, cancel one first"
        );
        let id = uuid::Uuid::new_v4().to_string();
        self.conn.execute(
            "INSERT INTO monitors(id,session,description,source,request_id,fingerprint,timeout_ms,status,created)
             VALUES(?,?,?,?,?,?,?,'running',?)",
            params![id,lease.id,spec.description,spec.kind(),spec.request_id,fingerprint,spec.timeout_ms.map(|t| t as i64),now()])?;
        Ok((self.monitor_info(&lease.id, &id)?, true))
    }

    pub fn monitor_info(&self, owner: &str, id: &str) -> Result<Value> {
        let (mut info, result) = self.conn.query_row(
            "SELECT description,source,request_id,timeout_ms,status,created,finished,events,dropped,result
             FROM monitors WHERE id=? AND session=?",params![id,owner],|r| {
                let timeout = r.get::<_,Option<i64>>(3)?;
                Ok((json!({
                    "id":id,"topic":format!("monitor.{id}"),"session":owner,
                    "description":r.get::<_,String>(0)?,"source":r.get::<_,String>(1)?,
                    "request_id":r.get::<_,Option<String>>(2)?,"timeout_ms":timeout,
                    "persistent":timeout.is_none(),"status":r.get::<_,String>(4)?,
                    "created_at":r.get::<_,i64>(5)?,"finished_at":r.get::<_,Option<i64>>(6)?,
                    "events":r.get::<_,i64>(7)?,"dropped":r.get::<_,i64>(8)?
                }),r.get::<_,Option<String>>(9)?))
            }).optional()?.context("monitor not found in this session")?;
        if let Some(result) = result {
            info.as_object_mut().unwrap().extend(serde_json::from_str::<
                serde_json::Map<String, Value>,
            >(&result)?);
        }
        Ok(info)
    }

    pub fn monitor_list(&self, owner: &str) -> Result<Value> {
        let mut ids = self.conn.prepare(
            "SELECT id FROM monitors WHERE session=? ORDER BY finished IS NULL DESC, created DESC,rowid DESC LIMIT 101")?
            .query_map([owner], |r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let truncated = ids.len() > 100;
        ids.truncate(100);
        let monitors = ids
            .iter()
            .map(|id| self.monitor_info(owner, id))
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({"monitors":monitors,"truncated":truncated}))
    }

    pub fn monitor_cancel(&self, owner: &str, id: &str) -> Result<Value> {
        self.conn.execute(
            "UPDATE monitors SET status='cancelling' WHERE session=? AND id=? AND finished IS NULL",
            params![owner, id],
        )?;
        self.monitor_info(owner, id)
    }

    pub fn cancel_persistent_monitors(&self, owner: &str) -> Result<Vec<String>> {
        Ok(self.conn.prepare("UPDATE monitors SET status='cancelling' WHERE session=? AND timeout_ms IS NULL AND finished IS NULL RETURNING id")?
            .query_map([owner], |r|r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn monitor_remove(&self, owner: &str, id: &str) -> Result<()> {
        ensure!(
            self.conn.execute(
                "DELETE FROM monitors WHERE session=? AND id=? AND finished IS NOT NULL",
                params![owner, id]
            )? == 1,
            "only finished monitors in this session can be removed"
        );
        Ok(())
    }

    pub fn monitor_batch(
        &mut self,
        id: &str,
        events: Vec<String>,
        dropped: u64,
        truncated: bool,
    ) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let (session, description, source) = tx.query_row(
            "SELECT session,description,source FROM monitors WHERE id=? AND finished IS NULL",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )?;
        let pending: u32 = tx.query_row(
            "SELECT COUNT(*) FROM inbox WHERE ack=0 AND task IS NOT NULL AND recipient=? AND json_extract(task,'$.id')=?",
            params![session,id],|r|r.get(0))?;
        let send = pending < 50 && !events.is_empty();
        let mut lost = dropped;
        if send {
            let mut meta = json!({"kind":"monitor","id":id,"description":description,"source":source,
                "event":"output","count":events.len(),"dropped":dropped,"truncated":truncated});
            if source == "ws" {
                // A text message can itself contain newlines.
                meta["message_bytes"] = json!(events.iter().map(String::len).collect::<Vec<_>>());
            }
            notify(&tx, &self.node, &session, meta, events.join("\n"))?;
        } else {
            lost += events.len() as u64;
        }
        tx.execute(
            "UPDATE monitors SET events=events+?,dropped=dropped+? WHERE id=?",
            params![
                if send { events.len() as i64 } else { 0 },
                i64::try_from(lost)?,
                id
            ],
        )?;
        tx.commit()?;
        Ok(send)
    }

    pub fn monitor_end(&mut self, id: &str, end: MonitorEnd) -> Result<()> {
        let tx = self.conn.transaction()?;
        let result = json!({"exit_code":end.exit_code,"signal":end.signal,"close_code":end.close_code,
            "error":end.error,"stdout_truncated":end.stdout_truncated,"stderr_truncated":end.stderr_truncated});
        let (session, description, source, events, dropped) = tx.query_row(
            "UPDATE monitors SET status=?,finished=?,result=? WHERE id=? AND finished IS NULL
             RETURNING session,description,source,events,dropped",
            params![end.status, now(), result.to_string(), id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )?;
        let mut meta = result;
        meta.as_object_mut().unwrap().extend(
            json!({"kind":"monitor","id":id,"description":description,
            "event":"exit","source":source,"status":end.status,"events":events,"dropped":dropped})
            .as_object()
            .unwrap()
            .clone(),
        );
        let body = format!(
            "Monitor {id} {}. Read captured output with agentmesh monitor output {id}.",
            end.status
        );
        notify(&tx, &self.node, &session, meta, body)?;
        tx.commit()?;
        Ok(())
    }

    pub fn cron_create(
        &self,
        session: &str,
        expression: &str,
        prompt: &str,
        recurring: bool,
        at: i64,
    ) -> Result<Value> {
        let mut plan = cron::plan(expression, prompt, recurring, at)?;
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM schedules WHERE session=?",
            [session],
            |r| r.get(0),
        )?;
        ensure!(count < 50, "this session already has 50 schedules");
        let id = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
        self.conn.execute("INSERT INTO schedules(id,session,cron,prompt,recurring,created,next_run,expires) VALUES(?,?,?,?,?,?,?,?)",
            params![id,session,expression,prompt,recurring,at,plan["next_run_ms"].as_i64(),plan["expires_at"].as_i64()])?;
        plan["id"] = json!(id);
        plan["topic"] = json!(format!("cron.{id}"));
        plan["session"] = json!(session);
        Ok(plan)
    }

    pub fn cron_list(&self, session: &str) -> Result<Value> {
        let mut query = self.conn.prepare("SELECT id,cron,prompt,recurring,created,next_run,expires FROM schedules WHERE session=? ORDER BY next_run,id")?;
        let mut rows = query.query([session])?;
        let mut tasks = Vec::new();
        while let Some(r) = rows.next()? {
            let id = r.get::<_, String>(0)?;
            let next = r.get::<_, i64>(5)?;
            tasks.push(json!({"id":id,"topic":format!("cron.{id}"),"cron":r.get::<_,String>(1)?,
                "prompt":r.get::<_,String>(2)?,"recurring":r.get::<_,bool>(3)?,"created_at":r.get::<_,i64>(4)?,
                "next_run_ms":next,"next_run":cron::display(next)?,"expires_at":r.get::<_,Option<i64>>(6)?}));
        }
        Ok(json!({"session":session,"tasks":tasks}))
    }

    pub fn cron_delete(&self, session: &str, id: &str) -> Result<Value> {
        ensure!(
            self.conn.execute(
                "DELETE FROM schedules WHERE session=? AND id=?",
                params![session, id]
            )? == 1,
            "schedule not found in this session"
        );
        Ok(json!({"id":id,"deleted":true}))
    }

    // One transaction per tick. A missed interval never causes a backlog of
    // prompts, even across a crash between inbox insertion and rescheduling.
    pub fn fire_due(&mut self, at: i64) -> Result<(usize, Option<i64>)> {
        let tx = self.conn.transaction()?;
        let due = tx.prepare(
            "SELECT c.id,c.session,c.cron,c.prompt,c.next_run,c.expires,s.seen>0 AND s.wake IS NOT NULL
             FROM schedules c JOIN sessions s ON s.id=c.session
             WHERE c.next_run<=? OR c.expires<=? ORDER BY c.next_run,c.id LIMIT 100")?
            .query_map(params![at,at], |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,
                r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,i64>(4)?,r.get::<_,Option<i64>>(5)?,r.get::<_,bool>(6)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut sent = 0;
        for (id, session, expression, prompt, due_at, expires, attached) in due {
            let active = expires.is_none_or(|end| at <= end);
            if active && attached && due_at <= at && at - due_at < 60_000 {
                let unread: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM inbox WHERE ack=0 AND task IS NOT NULL AND recipient=?
                        AND json_extract(task,'$.id')=? AND last_read IS NULL)",
                    params![session,id], |r|r.get(0))?;
                if !unread {
                    notify(
                        &tx,
                        &self.node,
                        &session,
                        json!({"kind":"cron","event":"prompt","id":id,
                        "cron":expression,"scheduled_at":due_at,"recurring":expires.is_some()}),
                        prompt,
                    )?;
                    sent += 1;
                }
            }
            if let Some(end) = expires
                && at < end
            {
                let next = cron::Schedule::parse(&expression)?.next(at)?;
                if next <= end {
                    tx.execute(
                        "UPDATE schedules SET next_run=? WHERE id=?",
                        params![next, id],
                    )?;
                    continue;
                }
            }
            tx.execute("DELETE FROM schedules WHERE id=?", [id])?;
        }
        let next = tx.query_row("SELECT min(CASE WHEN expires IS NULL THEN next_run ELSE min(next_run,expires) END) FROM schedules",[],|r|r.get(0))?;
        tx.commit()?;
        Ok((sent, next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Result<(Store, ExecutionLease)> {
        let mut db = Store::open(
            Path::new(":memory:"),
            iroh::SecretKey::generate().public().to_string(),
        )?;
        let lease = ExecutionLease {
            id: uuid::Uuid::new_v4().to_string(),
            execution: uuid::Uuid::new_v4().to_string(),
        };
        db.native(
            lease.clone(),
            "codex".into(),
            WakeTarget::Codex {
                binary: "/test".into(),
                thread: lease.id.clone(),
                home: Some("/test".into()),
            },
        )?;
        Ok((db, lease))
    }

    #[test]
    fn cron_skips_missed_intervals_and_rearms_after_read() -> Result<()> {
        let (mut db, lease) = session()?;
        let start = now();
        let plan = db.cron_create(&lease.id, "* * * * *", "check", true, start)?;
        let first = plan["next_run_ms"].as_i64().unwrap();
        let minute = 60_000;
        assert_eq!(db.fire_due(first - 1)?, (0, Some(first)));
        assert_eq!(db.fire_due(first + minute)?, (0, Some(first + 2 * minute)));
        assert_eq!(db.fire_due(first + 2 * minute)?.0, 1);
        assert_eq!(db.fire_due(first + 2 * minute)?.0, 0);
        assert_eq!(db.fire_due(first + 3 * minute)?.0, 0);
        let items = db.inbox(&lease.id, &lease.execution, 10)?;
        assert_eq!(items.as_array().unwrap().len(), 1);
        assert_eq!(items[0]["task"]["scheduled_at"], first + 2 * minute);
        assert_eq!(db.fire_due(first + 4 * minute)?.0, 1);
        assert_eq!(db.fire_due(start + cron::LIFETIME_MS + 1)?, (0, None));
        assert_eq!(db.cron_list(&lease.id)?["tasks"], json!([]));
        Ok(())
    }

    #[test]
    fn cron_quota_detach_and_last_possible_run() -> Result<()> {
        let (mut db, lease) = session()?;
        let start = now();
        let expr = "1 2 * * *";
        let first = cron::Schedule::parse(expr)?.next(start)?;
        for _ in 0..50 {
            db.cron_create(&lease.id, expr, "check", false, start)?;
        }
        assert!(
            db.cron_create(&lease.id, expr, "extra", false, start)
                .is_err()
        );
        assert!(db.retire(&lease.id, &lease.execution)?);
        assert_eq!(db.fire_due(first)?, (0, None));
        db.cron_create(&lease.id, expr, "check", true, start)?;
        db.conn
            .execute("UPDATE schedules SET expires=?", [first + 1])?;
        assert_eq!(db.fire_due(first)?, (0, None));
        Ok(())
    }

    #[test]
    fn monitor_backpressure_is_per_task_and_preserves_the_exit() -> Result<()> {
        let (mut db, lease) = session()?;
        let spec = MonitorSpec {
            source: crate::tasks::Source::Command {
                command: "true".into(),
                cwd: "/".into(),
                search_path: None,
            },
            description: "progress".into(),
            timeout_ms: Some(1000),
            request_id: None,
            patterns: Vec::new(),
            exit_only: false,
        };
        let (job, _) = db.monitor_start(&lease, &spec)?;
        let id = job["id"].as_str().unwrap();
        for i in 0..51 {
            assert_eq!(db.monitor_batch(id, vec![i.to_string()], 0, false)?, i < 50);
        }
        db.monitor_end(id, MonitorEnd::new("succeeded"))?;
        let batch = db.claim_wake(1)?.remove(0);
        assert_eq!(batch.total, 51);
        assert_eq!(batch.task.unwrap()["id"], id);
        assert!(batch.preview.is_none());
        let items = db.inbox(&lease.id, &lease.execution, 100)?;
        assert_eq!(items[50]["task"]["event"], "exit");
        assert_eq!(items[50]["task"]["dropped"], 1);
        Ok(())
    }
}
