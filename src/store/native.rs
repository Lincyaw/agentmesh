use super::*;

// Preserve old session data while retiring the generated IDs. Never merge two
// different sessions merely because their names or UUIDs happen to collide.
pub(super) fn initialize(conn: &Connection, node: &str) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    let migrated = tx.table_exists(None, "native_sessions")?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_sessions(
        id TEXT PRIMARY KEY, entry TEXT NOT NULL, home TEXT, claimed INTEGER NOT NULL);
        CREATE TEMP VIEW IF NOT EXISTS routes AS
        SELECT s.*, (s.seen>0 AND n.id IS NOT NULL) AS persistent
        FROM sessions s LEFT JOIN native_sessions n ON s.id=n.id;",
    )?;
    if migrated {
        tx.commit()?;
        return Ok(());
    }
    let legacy = tx
        .prepare(
            "SELECT s.id,r.thread,s.wake,s.seen FROM sessions s JOIN reminders r ON r.session=s.id
        WHERE r.thread IS NOT NULL AND NOT EXISTS(SELECT 1 FROM native_sessions WHERE id=s.id)",
        )?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (old, id, wake, seen) in legacy {
        if old != id {
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?)",
                [&id],
                |r| r.get::<_, bool>(0),
            )? {
                continue;
            }
            for (table, col) in [
                ("sessions", "id"),
                ("reminders", "session"),
                ("event_subscriptions", "session"),
                ("inbox", "recipient"),
            ] {
                tx.execute(
                    &format!("UPDATE {table} SET {col}=? WHERE {col}=?"),
                    params![id, old],
                )?;
            }
            let before = format!("{node}/{old}");
            let after = format!("{node}/{id}");
            tx.execute(
                "UPDATE groups SET members=replace(members,?,?) WHERE instr(members,?)>0",
                params![before, after, before],
            )?;
            tx.execute("UPDATE outbox SET recipient=?,body=json_set(body,'$.to',?) WHERE recipient=? AND status='pending'",params![after,after,before])?;
        }
        let mut target = wake
            .map(|s| serde_json::from_str::<WakeTarget>(&s))
            .transpose()?;
        let mut entry = "codex".to_string();
        let mut profile = None;
        if let Some(WakeTarget::Codex { home, binary, .. }) = &mut target {
            profile = home.clone();
            if let Some(name) = home
                .as_deref()
                .and_then(|h| Path::new(h).file_name())
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix('.'))
                .filter(|n| crate::native::CODEX.contains(n))
            {
                entry = name.to_string();
                if let Some(path) = crate::setup::harness_binary(name) {
                    *binary = path.to_string_lossy().into_owned();
                }
            }
        }
        let active = seen > now() - LEASE_MS && target.is_some();
        tx.execute(
            "UPDATE sessions SET execution=?,harness=?,seen=?,wake=? WHERE id=?",
            params![
                uuid::Uuid::new_v4().to_string(),
                entry,
                if active { seen } else { 0 },
                target.map(|t| serde_json::to_string(&t)).transpose()?,
                id
            ],
        )?;
        tx.execute(
            "INSERT INTO native_sessions VALUES(?,?,?,0)",
            params![id, entry, profile],
        )?;
    }
    tx.commit()?;
    Ok(())
}

impl Store {
    pub fn native(
        &mut self,
        lease: ExecutionLease,
        entry: String,
        target: WakeTarget,
    ) -> Result<Value> {
        let ExecutionLease { id, execution } = lease;
        ensure!(
            uuid::Uuid::parse_str(&id)?.to_string() == id,
            "expected a canonical session UUID"
        );
        uuid::Uuid::parse_str(&execution)?;
        let home = match &target {
            WakeTarget::Codex { thread, home, .. } => {
                ensure!(
                    thread == &id
                        && crate::native::CODEX.contains(&entry.as_str())
                        && home.is_some(),
                    "invalid Codex route"
                );
                home.as_deref()
            }
            WakeTarget::Claude { .. } => {
                ensure!(
                    matches!(entry.as_str(), "claude" | "tclaude"),
                    "invalid Claude route"
                );
                None
            }
        };
        let tx = self.conn.transaction()?;
        let previous=tx.query_row("SELECT s.execution,n.entry,n.home,n.claimed FROM sessions s LEFT JOIN native_sessions n ON n.id=s.id WHERE s.id=?",
            [&id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<bool>>(3)?))).optional()?;
        if let Some((token, registered, profile, claimed)) = previous {
            ensure!(
                registered.is_some(),
                "session already belongs to a different registration"
            );
            if claimed == Some(true) || profile.is_some() {
                ensure!(
                    registered.as_deref() == Some(&entry) && profile.as_deref() == home,
                    "session is pinned to another entry or home"
                );
            }
            if claimed == Some(true) {
                ensure!(token == execution, "session credential mismatch");
            }
        }
        let name = format!("{entry}-{}", &id[..8]);
        tx.execute("INSERT INTO sessions VALUES(?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name,
            harness=excluded.harness,execution=excluded.execution,seen=excluded.seen,wake=excluded.wake",
            params![id,name,entry,execution,now(),serde_json::to_string(&target)?])?;
        tx.execute(
            "INSERT OR REPLACE INTO native_sessions VALUES(?,?,?,1)",
            params![id, entry, home],
        )?;
        if home.is_some() {
            tx.execute("INSERT INTO reminders(session,thread) VALUES(?1,?1) ON CONFLICT(session) DO UPDATE SET thread=excluded.thread",[&id])?;
        }
        tx.commit()?;
        Ok(json!(Session {
            address: format!("{}/{}", self.node, id),
            id,
            name,
            harness: entry,
            online: true,
            wake: true
        }))
    }

    pub fn reply(&mut self, lease: ExecutionLease, message: String, body: String) -> Result<Value> {
        self.authorize(&lease.id, &lease.execution)?;
        uuid::Uuid::parse_str(&message)?;
        let originals = self
            .conn
            .prepare("SELECT body FROM inbox WHERE recipient=? AND id=? LIMIT 2")?
            .query_map(params![lease.id, message], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ensure!(
            originals.len() == 1,
            "unknown or ambiguous message ID in this session"
        );
        let original: Message = serde_json::from_str(&originals[0])?;
        ensure!(
            !original.from.starts_with("local-event:"),
            "events cannot receive replies"
        );
        self.enqueue(Outgoing {
            from: lease.id,
            execution: lease.execution,
            to: vec![original.from],
            group: None,
            conversation: Some(original.conversation),
            reply_to: Some(message),
            body,
        })
    }
}
