use crate::protocol::*;
mod mailbox;
mod native;
mod tasks;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
pub(crate) use tasks::MonitorEnd;

#[derive(Clone)]
pub struct Database(Arc<Mutex<Store>>);

impl Database {
    pub fn open(path: &Path, node: String) -> Result<Self> {
        Ok(Self(Arc::new(Mutex::new(Store::open(path, node)?))))
    }
    pub async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let store = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = store
                .lock()
                .map_err(|_| anyhow::anyhow!("database lock poisoned"))?;
            f(&mut guard)
        })
        .await?
    }
}

pub struct Store {
    conn: Connection,
    node: String,
}

impl Store {
    fn open(path: &Path, node: String) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
          CREATE TABLE IF NOT EXISTS peers(id TEXT PRIMARY KEY,ticket TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY,name TEXT NOT NULL,harness TEXT NOT NULL,execution TEXT NOT NULL,seen INTEGER NOT NULL,wake TEXT);
          CREATE TABLE IF NOT EXISTS inbox(sender TEXT NOT NULL,id TEXT NOT NULL,recipient TEXT NOT NULL,body TEXT NOT NULL,ack INTEGER NOT NULL DEFAULT 0,native TEXT,received INTEGER NOT NULL,PRIMARY KEY(sender,id,recipient));
          CREATE TABLE IF NOT EXISTS outbox(id TEXT NOT NULL,recipient TEXT NOT NULL,body TEXT NOT NULL,status TEXT NOT NULL DEFAULT 'pending',attempts INTEGER NOT NULL DEFAULT 0,next_attempt INTEGER NOT NULL DEFAULT 0,error TEXT,PRIMARY KEY(id,recipient));
          CREATE INDEX IF NOT EXISTS pending_outbox ON outbox(status,next_attempt);
          CREATE TABLE IF NOT EXISTS groups(name TEXT PRIMARY KEY,members TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS event_subscriptions(session TEXT NOT NULL,topic TEXT NOT NULL,PRIMARY KEY(session,topic));
          CREATE INDEX IF NOT EXISTS subscribers_by_topic ON event_subscriptions(topic,session);")?;
        conn.execute_batch("CREATE TABLE IF NOT EXISTS network_config(id INTEGER PRIMARY KEY CHECK(id=1),key TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS network_members(id TEXT PRIMARY KEY,ticket TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS invitations(digest TEXT PRIMARY KEY,expires INTEGER NOT NULL,claimed_by TEXT);")?;
        mailbox::initialize(&conn)?;
        native::initialize(&conn, &node)?;
        let mut store = Self { conn, node };
        store.initialize_tasks()?;
        Ok(store)
    }
    pub fn add_peer(&mut self, ticket: Ticket) -> Result<()> {
        ensure!(ticket.version == 1, "unsupported ticket version");
        validate_text(&ticket.name, "peer name", 128)?;
        let id = ticket.address.id.to_string();
        ensure!(id != self.node, "cannot pair with self");
        ensure!(
            serde_json::to_vec(&ticket)?.len() <= 4096,
            "peer ticket exceeds 4096 bytes"
        );
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM peers", [], |r| r.get(0))?;
        ensure!(
            count < 256 || self.trusted(&id)?,
            "at most 256 directly paired machines are supported"
        );
        self.conn.execute(
            "INSERT INTO peers VALUES(?,?) ON CONFLICT(id) DO UPDATE SET ticket=excluded.ticket",
            params![id, serde_json::to_string(&ticket)?],
        )?;
        Ok(())
    }
    pub fn peers(&self) -> Result<Vec<Ticket>> {
        let mut stmt = self.conn.prepare("SELECT ticket FROM peers ORDER BY id")?;
        let texts = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        texts
            .into_iter()
            .map(|s| Ok(serde_json::from_str(&s)?))
            .collect()
    }
    pub fn network(&self) -> Result<Option<Network>> {
        let key: Option<String> = self
            .conn
            .query_row("SELECT key FROM network_config WHERE id=1", [], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(key) = key else { return Ok(None) };
        let mut stmt = self
            .conn
            .prepare("SELECT ticket FROM network_members ORDER BY id")?;
        let members = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|s| Ok(serde_json::from_str(&s)?))
            .collect::<Result<Vec<_>>>()?;
        Ok(Some(Network { key, members }))
    }
    pub fn merge_network(&mut self, network: Network) -> Result<Network> {
        ensure!(
            network.members.len() <= 256,
            "network supports at most 256 machines"
        );
        crate::network::validate_key(&network.key)?;
        let old = self.network()?;
        if let Some(ref old) = old {
            ensure!(
                crate::network::same_key(&old.key, &network.key),
                "machine already belongs to a different network"
            );
        }
        let mut members = std::collections::BTreeMap::new();
        for member in old
            .into_iter()
            .flat_map(|n| n.members)
            .chain(network.members)
        {
            crate::network::validate_ticket(&member)?;
            members.insert(member.address.id.to_string(), member);
        }
        ensure!(
            members.len() <= 256,
            "network supports at most 256 machines"
        );
        let existing = self
            .peers()?
            .into_iter()
            .map(|p| p.address.id.to_string())
            .collect::<std::collections::BTreeSet<_>>();
        let total = existing
            .iter()
            .cloned()
            .chain(members.keys().filter(|id| **id != self.node).cloned())
            .collect::<std::collections::BTreeSet<_>>();
        ensure!(
            total.len() <= 256,
            "at most 256 paired machines are supported"
        );
        let transaction = self.conn.savepoint()?;
        transaction.execute(
            "INSERT INTO network_config VALUES(1,?) ON CONFLICT(id) DO NOTHING",
            [&network.key],
        )?;
        for (id, ticket) in &members {
            let encoded = serde_json::to_string(ticket)?;
            transaction.execute("INSERT INTO network_members VALUES(?,?) ON CONFLICT(id) DO UPDATE SET ticket=excluded.ticket", params![id,encoded])?;
            if *id != self.node {
                transaction.execute("INSERT INTO peers VALUES(?,?) ON CONFLICT(id) DO UPDATE SET ticket=excluded.ticket", params![id,encoded])?;
            }
        }
        transaction.commit()?;
        Ok(Network {
            key: network.key,
            members: members.into_values().collect(),
        })
    }
    pub fn create_invite(&mut self, ticket: Ticket, ttl_seconds: u64) -> Result<Invitation> {
        ensure!(
            (1..=86400).contains(&ttl_seconds),
            "invitation lifetime must be 1..=86400 seconds"
        );
        let network = self.network()?.unwrap_or_else(|| Network {
            key: crate::network::random_secret(),
            members: vec![],
        });
        self.merge_network(Network {
            key: network.key,
            members: vec![ticket.clone()],
        })?;
        let invitation = Invitation {
            version: 1,
            inviter: ticket,
            secret: crate::network::random_secret(),
            expires_at: now() + ttl_seconds as i64 * 1000,
        };
        self.conn
            .execute("DELETE FROM invitations WHERE expires<?", [now()])?;
        self.conn.execute(
            "INSERT INTO invitations VALUES(?,?,NULL)",
            params![
                crate::network::digest(&invitation.secret),
                invitation.expires_at
            ],
        )?;
        Ok(invitation)
    }
    pub fn redeem_invite(&mut self, secret: &str, member: Ticket) -> Result<Network> {
        crate::network::validate_key(secret)?;
        let digest = crate::network::digest(secret);
        let id = member.address.id.to_string();
        let valid = self.conn.query_row("SELECT 1 FROM invitations WHERE digest=? AND expires>? AND (claimed_by IS NULL OR claimed_by=?)",params![digest,now(),id], |_| Ok(())).optional()?.is_some();
        ensure!(valid, "invitation is invalid, expired or already used");
        self.conn.execute_batch("SAVEPOINT redeem_invitation")?;
        let result = (|| {
            let network = self.network()?.context("network not initialized")?;
            let network = self.merge_network(Network {
                key: network.key,
                members: vec![member],
            })?;
            self.conn.execute(
                "UPDATE invitations SET claimed_by=? WHERE digest=?",
                params![id, digest],
            )?;
            Ok(network)
        })();
        if result.is_err() {
            self.conn.execute_batch("ROLLBACK TO redeem_invitation")?;
        }
        self.conn.execute_batch("RELEASE redeem_invitation")?;
        result
    }
    pub fn trusted(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM peers WHERE id=?", [id], |_| Ok(()))
            .optional()?
            .is_some())
    }
    pub fn register(
        &mut self,
        id: Option<String>,
        name: String,
        harness: String,
    ) -> Result<Registration> {
        validate_text(&name, "session name", 128)?;
        ensure!(
            ["claude", "tclaude", "codex", "tcodex", "generic"].contains(&harness.as_str()),
            "harness must be claude, tclaude, codex, tcodex or generic"
        );
        let id = id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        uuid::Uuid::parse_str(&id)?;
        ensure!(
            !self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM native_sessions WHERE id=?)",
                [&id],
                |r| r.get::<_, bool>(0)
            )?,
            "native session ID reserved"
        );
        let live = self
            .conn
            .query_row("SELECT seen FROM sessions WHERE id=?", [&id], |r| {
                r.get::<_, i64>(0)
            })
            .optional()?;
        ensure!(
            live.is_none_or(|seen| seen <= now() - LEASE_MS),
            "session already has a live execution"
        );
        let execution = uuid::Uuid::new_v4().to_string();
        self.conn.execute("INSERT INTO sessions VALUES(?,?,?,?,?,NULL) ON CONFLICT(id) DO UPDATE SET name=excluded.name,harness=excluded.harness,execution=excluded.execution,seen=excluded.seen,wake=NULL",params![id,name,harness,execution,now()])?;
        Ok(Registration {
            session: Session {
                address: format!("{}/{}", self.node, id),
                id,
                name,
                harness,
                online: true,
                wake: false,
            },
            execution,
        })
    }
    pub fn authorize(&self, id: &str, execution: &str) -> Result<()> {
        let valid = self
            .conn
            .query_row(
                "SELECT 1 FROM routes WHERE id=? AND execution=? AND (persistent OR seen>?)",
                params![id, execution, now() - LEASE_MS],
                |_| Ok(()),
            )
            .optional()?;
        ensure!(
            valid.is_some(),
            "session execution expired or replaced; reconnect your session"
        );
        Ok(())
    }
    pub fn heartbeat(&mut self, id: &str, execution: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE sessions SET seen=? WHERE id=? AND execution=? AND seen>0",
            params![now(), id, execution],
        )?;
        ensure!(
            changed == 1,
            "session execution retired or replaced; reconnect your session"
        );
        Ok(())
    }
    pub fn retire(&mut self, id: &str, execution: &str) -> Result<bool> {
        let matched = self.conn.execute(
            "UPDATE sessions SET seen=0,wake=NULL WHERE id=? AND execution=?",
            params![id, execution],
        )?;
        Ok(matched == 1)
    }
    pub fn attach(&mut self, id: &str, target: WakeTarget) -> Result<()> {
        ensure!(
            !self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM native_sessions WHERE id=?)",
                [id],
                |r| r.get::<_, bool>(0)
            )?,
            "native sessions manage their own route"
        );
        self.bind(id, target)?;
        Ok(())
    }
    pub fn directory(&self, after: Option<String>) -> Result<DirectoryPage> {
        if let Some(ref cursor) = after {
            uuid::Uuid::parse_str(cursor)?;
        }
        let mut stmt = self.conn.prepare(
            "SELECT id,name,harness,seen,wake IS NOT NULL,persistent FROM routes WHERE id>? ORDER BY id LIMIT 201",
        )?;
        let mut sessions: Vec<Session> = stmt
            .query_map([after.unwrap_or_default()], |r| {
                let id: String = r.get(0)?;
                Ok(Session {
                    id: id.clone(),
                    address: format!("{}/{}", self.node, id),
                    name: r.get(1)?,
                    harness: r.get(2)?,
                    online: r.get::<_, bool>(5)? || r.get::<_, i64>(3)? > now() - LEASE_MS,
                    wake: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let next_cursor = if sessions.len() > 200 {
            sessions.truncate(200);
            sessions.last().map(|s| s.id.clone())
        } else {
            None
        };
        Ok(DirectoryPage {
            sessions,
            next_cursor,
        })
    }
    pub fn groups(&self, after: Option<String>) -> Result<Value> {
        let mut stmt = self
            .conn
            .prepare("SELECT name,members FROM groups WHERE name>? ORDER BY name LIMIT 33")?;
        let rows = stmt
            .query_map([after.unwrap_or_default()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut groups = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        for (name, members) in rows {
            let value = json!({"name":name,"members":serde_json::from_str::<Value>(&members)?});
            let size = serde_json::to_vec(&value)?.len() + 1;
            if groups.len() == 32 || bytes + size > MAX_FRAME / 2 {
                more = true;
                break;
            }
            bytes += size;
            groups.push(value);
        }
        let next_cursor = if more {
            groups.last().map(|g| g["name"].clone())
        } else {
            None
        };
        Ok(json!({"groups":groups,"next_cursor":next_cursor}))
    }
    pub fn group_set(&mut self, name: &str, members: Vec<String>) -> Result<()> {
        validate_text(name, "group name", 128)?;
        ensure!(
            !members.is_empty() && members.len() <= 256,
            "group requires 1..=256 members"
        );
        let mut unique = std::collections::BTreeSet::new();
        for member in members {
            self.validate_recipient(&member)?;
            unique.insert(member);
        }
        self.conn.execute("INSERT INTO groups VALUES(?,?) ON CONFLICT(name) DO UPDATE SET members=excluded.members",params![name,serde_json::to_string(&unique)?])?;
        Ok(())
    }
    fn validate_recipient(&self, address: &str) -> Result<()> {
        let (node, id) = split_address(address)?;
        if node == self.node {
            ensure!(
                self.conn
                    .query_row("SELECT 1 FROM sessions WHERE id=?", [id], |_| Ok(()))
                    .optional()?
                    .is_some(),
                "unknown local recipient"
            );
        } else {
            ensure!(self.trusted(node)?, "recipient machine is not paired");
        }
        Ok(())
    }
    pub fn event(&mut self, command: LocalEvent) -> Result<Value> {
        match command {
            LocalEvent::Move { from, to, topic } => {
                validate_topic(&topic)?;
                self.validate_recipient(&format!("{}/{}", self.node, to))?;
                ensure!(from != to, "choose a different destination");
                let tx = self.conn.transaction()?;
                let count: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM event_subscriptions WHERE session=?",
                    [&to],
                    |r| r.get(0),
                )?;
                ensure!(count < 128, "at most 128 topics per session");
                ensure!(tx.execute("UPDATE OR IGNORE event_subscriptions SET session=? WHERE session=? AND topic=?",params![to,from,topic])? == 1, "source subscription missing or destination already subscribed");
                tx.commit()?;
                Ok(json!({"from":from,"to":to,"topic":topic,"changed":true}))
            }
            LocalEvent::Subscribe { session, topic } => {
                self.validate_recipient(&format!("{}/{}", self.node, session))?;
                validate_topic(&topic)?;
                let existing: bool = self.conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM event_subscriptions WHERE session=? AND topic=?)",
                    params![session, topic],
                    |r| r.get(0),
                )?;
                if !existing {
                    let topics: i64 = self.conn.query_row(
                        "SELECT COUNT(*) FROM event_subscriptions WHERE session=?",
                        [&session],
                        |r| r.get(0),
                    )?;
                    let subscribers: i64 = self.conn.query_row(
                        "SELECT COUNT(*) FROM event_subscriptions WHERE topic=?",
                        [&topic],
                        |r| r.get(0),
                    )?;
                    ensure!(topics < 128, "at most 128 topics per session");
                    ensure!(subscribers < 256, "at most 256 subscribers per topic");
                    self.conn.execute(
                        "INSERT INTO event_subscriptions(session,topic,subscription_id) VALUES(?,?,lower(hex(randomblob(16))))",
                        params![session, topic],
                    )?;
                }
                let subscription_id: String = self.conn.query_row(
                    "SELECT subscription_id FROM event_subscriptions WHERE session=? AND topic=?",
                    params![session, topic],
                    |r| r.get(0),
                )?;
                Ok(
                    json!({"session":session,"topic":topic,"changed":!existing,"subscription_id":subscription_id}),
                )
            }
            LocalEvent::Unsubscribe { session, topic } => {
                self.validate_recipient(&format!("{}/{}", self.node, session))?;
                validate_topic(&topic)?;
                let changed = self.conn.execute(
                    "DELETE FROM event_subscriptions WHERE session=? AND topic=?",
                    params![session, topic],
                )? > 0;
                Ok(json!({"session":session,"topic":topic,"changed":changed}))
            }
            LocalEvent::List { session } => {
                self.validate_recipient(&format!("{}/{}", self.node, session))?;
                let topics = self
                    .conn
                    .prepare(
                        "SELECT topic,subscription_id FROM event_subscriptions WHERE session=? ORDER BY topic",
                    )?
                    .query_map([&session], |r| Ok((r.get::<_, String>(0)?,r.get::<_,String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let ids: std::collections::BTreeMap<_, _> = topics.iter().cloned().collect();
                Ok(
                    json!({"session":session,"topics":ids.keys().collect::<Vec<_>>(),"subscription_ids":ids}),
                )
            }
            LocalEvent::Publish { topic, body } => {
                validate_topic(&topic)?;
                validate_text(&body, "event body", MAX_MESSAGE_BODY)?;
                let id = uuid::Uuid::new_v4().to_string();
                let sent_at = now();
                let from = format!("local-event:{}", self.node);
                let conversation = format!("event:{topic}");
                let tx = self.conn.transaction()?;
                let sessions = tx
                    .prepare(
                        "SELECT session,subscription_id FROM event_subscriptions WHERE topic=? ORDER BY session",
                    )?
                    .query_map([&topic], |r| Ok((r.get::<_, String>(0)?,r.get::<_,String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut recipients = Vec::with_capacity(sessions.len());
                for (session, subscription_id) in sessions {
                    let to = format!("{}/{}", self.node, session);
                    let msg = Message {
                        id: id.clone(),
                        from: from.clone(),
                        to: to.clone(),
                        body: body.clone(),
                        conversation: conversation.clone(),
                        reply_to: None,
                        sent_at,
                    };
                    // A local inbox commit is durable and is picked up by the same
                    // acknowledgement and native reminder paths as other mail.
                    tx.execute(
                        "INSERT INTO inbox(sender,id,recipient,body,received,subscription_id) VALUES(?,?,?,?,?,?)",
                        params![
                            self.node,
                            id,
                            session,
                            serde_json::to_string(&msg)?,
                            sent_at,subscription_id
                        ],
                    )?;
                    recipients.push(to);
                }
                tx.commit()?;
                Ok(json!({"id":id,"topic":topic,"recipients":recipients}))
            }
        }
    }
    pub fn enqueue(&mut self, input: Outgoing) -> Result<Value> {
        let Outgoing {
            from,
            execution,
            mut to,
            group,
            body,
            conversation,
            reply_to,
        } = input;
        self.authorize(&from, &execution)?;
        validate_text(&body, "message body", MAX_MESSAGE_BODY)?;
        if let Some(ref value) = conversation {
            validate_text(value, "conversation", 256)?;
        }
        if let Some(ref value) = reply_to {
            uuid::Uuid::parse_str(value)?;
        }
        ensure!(
            group.is_none() || to.is_empty(),
            "choose recipients or a group, not both"
        );
        if let Some(ref group) = group {
            let members: String = self
                .conn
                .query_row("SELECT members FROM groups WHERE name=?", [group], |r| {
                    r.get(0)
                })
                .optional()?
                .context("group not found")?;
            to = serde_json::from_str(&members)?;
        }
        let to = to.into_iter().collect::<std::collections::BTreeSet<_>>();
        ensure!(
            !to.is_empty() && to.len() <= 256,
            "requires 1..=256 recipients"
        );
        for address in &to {
            self.validate_recipient(address)?;
        }
        let id = uuid::Uuid::new_v4().to_string();
        let conversation = conversation.unwrap_or_else(|| {
            group
                .map(|g| format!("group:{}/{g}", self.node))
                .unwrap_or_else(|| id.clone())
        });
        let sender = format!("{}/{}", self.node, from);
        let tx = self.conn.transaction()?;
        for target in &to {
            let msg = Message {
                id: id.clone(),
                from: sender.clone(),
                to: target.clone(),
                body: body.clone(),
                conversation: conversation.clone(),
                reply_to: reply_to.clone(),
                sent_at: now(),
            };
            // Local recipients do not need to wait for a slow remote delivery batch.
            let content = serde_json::to_string(&msg)?;
            let (node, recipient) = split_address(target)?;
            let status = if node == self.node {
                tx.execute(
                    "INSERT INTO inbox(sender,id,recipient,body,received) VALUES(?,?,?,?,?)",
                    params![node, id, recipient, content, msg.sent_at],
                )?;
                "delivered"
            } else {
                "pending"
            };
            tx.execute(
                "INSERT INTO outbox(id,recipient,body,status) VALUES(?,?,?,?)",
                params![id, target, content, status],
            )?;
        }
        tx.commit()?;
        Ok(json!({"id":id,"conversation":conversation,"recipients":to,"status":"queued"}))
    }
    pub fn receive(&mut self, peer: &str, msg: Message) -> Result<()> {
        uuid::Uuid::parse_str(&msg.id)?;
        let (source, _) = split_address(&msg.from)?;
        ensure!(
            source == peer,
            "sender identity does not match authenticated peer"
        );
        let (target, id) = split_address(&msg.to)?;
        ensure!(target == self.node, "message addressed to another machine");
        validate_text(&msg.body, "message body", MAX_MESSAGE_BODY)?;
        validate_text(&msg.conversation, "conversation", 256)?;
        if let Some(ref reply) = msg.reply_to {
            uuid::Uuid::parse_str(reply)?;
        }
        self.validate_recipient(&msg.to)?;
        let content = serde_json::to_string(&msg)?;
        let old = self
            .conn
            .query_row(
                "SELECT body FROM inbox WHERE sender=? AND id=? AND recipient=?",
                params![peer, msg.id, id],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        if let Some(old) = old {
            ensure!(old == content, "message ID reused with different content");
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO inbox(sender,id,recipient,body,received) VALUES(?,?,?,?,?)",
            params![peer, msg.id, id, content, now()],
        )?;
        Ok(())
    }
    pub fn pending(&self) -> Result<Vec<Message>> {
        let mut stmt=self.conn.prepare("SELECT body FROM outbox WHERE status='pending' AND next_attempt<=? ORDER BY rowid LIMIT 64")?;
        let rows = stmt
            .query_map([now()], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|s| Ok(serde_json::from_str(&s)?))
            .collect()
    }
    pub fn finish_delivery(&mut self, msg: &Message, error: Option<String>) -> Result<()> {
        if let Some(error) = error {
            self.conn.execute("UPDATE outbox SET attempts=attempts+1,next_attempt=?+MIN(30000,1000*(1<<MIN(attempts,5))),error=? WHERE id=? AND recipient=?",params![now(),error,msg.id,msg.to])?;
        } else {
            self.conn.execute(
                "UPDATE outbox SET status='delivered',error=NULL WHERE id=? AND recipient=?",
                params![msg.id, msg.to],
            )?;
        }
        Ok(())
    }
    #[cfg(test)]
    fn inbox(&self, id: &str, execution: &str, limit: usize) -> Result<Value> {
        self.filtered_inbox(id, execution, limit, None, None)
    }
    pub fn filtered_inbox(
        &self,
        id: &str,
        execution: &str,
        limit: usize,
        topic: Option<String>,
        subscription_id: Option<String>,
    ) -> Result<Value> {
        self.authorize(id, execution)?;
        ensure!((1..=100).contains(&limit), "limit must be 1..=100");
        if let Some(t) = &topic {
            validate_topic(t)?;
        }
        let mut stmt=self.conn.prepare("SELECT body,native,subscription_id,task FROM inbox WHERE recipient=?1 AND ack=0 AND (?5 IS NULL OR subscription_id=?5) AND
            (?2 IS NULL OR (json_extract(body,'$.from')=?3 AND json_extract(body,'$.conversation')='event:'||?2))
            ORDER BY received,rowid LIMIT ?4")?;
        let rows = stmt
            .query_map(
                params![
                    id,
                    topic,
                    format!("local-event:{}", self.node),
                    limit as i64,
                    subscription_id
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut messages = Vec::new();
        let mut bytes = 0;
        for (body, wake, subscription, task) in rows {
            let mut item =
                json!({"message":serde_json::from_str::<Value>(&body)?,"wake_outcome":wake});
            if let Some(key) = subscription {
                item["subscription_id"] = json!(key);
            }
            if let Some(meta) = task {
                item["task"] = serde_json::from_str(&meta)?;
            }
            let size = serde_json::to_vec(&item)?.len() + 1;
            if bytes + size > MAX_FRAME / 2 {
                break;
            }
            bytes += size;
            messages.push(item);
        }
        drop(stmt);
        let ids = serde_json::to_string(
            &messages
                .iter()
                .map(|item| &item["message"]["id"])
                .collect::<Vec<_>>(),
        )?;
        let tx = self.conn.unchecked_transaction()?;
        mailbox::consume_reminder(&tx, id, &ids)?;
        tx.execute(
            "UPDATE inbox SET last_read=? WHERE recipient=? AND ack=0 AND id IN (SELECT value FROM json_each(?))",
            params![now(),id,ids],
        )?;
        tx.commit()?;
        Ok(Value::Array(messages))
    }
    pub fn ack(&mut self, id: &str, execution: &str, messages: Vec<String>) -> Result<usize> {
        self.authorize(id, execution)?;
        ensure!(messages.len() <= 100, "at most 100 acknowledgements");
        for message in &messages {
            uuid::Uuid::parse_str(message)?;
        }
        let ids = serde_json::to_string(&messages)?;
        let tx = self.conn.transaction()?;
        mailbox::consume_reminder(&tx, id, &ids)?;
        let changed = tx.execute(
            "UPDATE inbox SET ack=1 WHERE recipient=? AND ack=0 AND id IN (SELECT value FROM json_each(?))",
            params![id,ids],
        )?;
        tx.commit()?;
        Ok(changed)
    }
    pub fn deliveries(&self) -> Result<Value> {
        let mut stmt = self.conn.prepare(
            "SELECT id,recipient,status,attempts,error FROM outbox ORDER BY rowid DESC LIMIT 100",
        )?;
        Ok(Value::Array(stmt.query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"recipient":r.get::<_,String>(1)?,"status":r.get::<_,String>(2)?,"attempts":r.get::<_,i64>(3)?,"error":r.get::<_,Option<String>>(4)?})))?.collect::<rusqlite::Result<_>>()?))
    }
}

fn validate_topic(topic: &str) -> Result<()> {
    ensure!(
        topic.len() <= 128
            && topic.split('.').all(|segment| {
                !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            }),
        "topic must use dot-separated segments of letters, digits, underscores or hyphens (max 128 bytes)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database() -> Store {
        Store::open(
            Path::new(":memory:"),
            iroh::SecretKey::generate().public().to_string(),
        )
        .unwrap()
    }

    #[test]
    fn one_reminder_per_session_until_read() -> Result<()> {
        let mut db = database();
        let reg = db.register(None, "mail".into(), "codex".into())?;
        let id = &reg.session.id;
        db.attach(
            id,
            WakeTarget::Codex {
                binary: "/test".into(),
                thread: id.clone(),
                home: None,
            },
        )?;
        db.event(LocalEvent::Subscribe {
            session: id.clone(),
            topic: "build".into(),
        })?;
        let publish = || LocalEvent::Publish {
            topic: "build".into(),
            body: "ok".into(),
        };
        let advance = |db: &Store| -> Result<()> {
            db.conn.execute_batch(
                "UPDATE reminders SET last_attempt=0; UPDATE inbox SET retry_at=0;",
            )?;
            Ok(())
        };
        for _ in 0..50 {
            db.event(publish())?;
        }
        let first = db.claim_wake(8)?.remove(0);
        assert_eq!(first.total, 50);
        db.event(publish())?;
        db.finish_wake(id, &first.message, "submitted")?;
        advance(&db)?;
        db.event(publish())?;
        mailbox::initialize(&db.conn)?;
        assert!(db.claim_wake(8)?.is_empty());
        let report = db.inspect(Some(id.clone()))?;
        assert_eq!(report["sessions"][0]["awaiting_read"], true);
        assert_eq!(report["sessions"][0]["pending"], 52);
        assert!(report["sessions"][0]["next_eligible_ms"].is_null());
        assert_eq!(
            db.filtered_inbox(id, &reg.execution, 20, Some("other".into()), None)?,
            json!([])
        );
        db.event(publish())?;
        assert!(db.claim_wake(8)?.is_empty());
        assert_eq!(
            db.inbox(id, &reg.execution, 20)?.as_array().unwrap().len(),
            20
        );
        assert!(db.claim_wake(8)?.is_empty());
        let next = db.event(publish())?;
        let second = db.claim_wake(8)?.remove(0);
        assert_eq!(second.total, 1);
        assert_eq!(second.message, next["id"]);
        // Re-reading old pages must not release a newer outstanding reminder.
        db.inbox(id, &reg.execution, 20)?;
        db.event(publish())?;
        advance(&db)?;
        db.finish_wake(id, &second.message, "submitted")?;
        assert!(db.claim_wake(8)?.is_empty());
        db.ack(id, &reg.execution, vec![second.message])?;
        assert!(db.claim_wake(8)?.is_empty());
        db.event(publish())?;
        let third = db.claim_wake(8)?.remove(0);
        assert_eq!(third.total, 1);
        assert_eq!(
            db.inbox(id, &reg.execution, 100)?.as_array().unwrap().len(),
            55
        );
        // A late worker result must not silence post-read arrivals.
        db.event(publish())?;
        db.finish_wake(id, &third.message, "uncertain")?;
        advance(&db)?;
        assert_eq!(db.claim_wake(8)?.remove(0).total, 1);
        Ok(())
    }

    #[test]
    fn reminder_limits_survive_reconnect_and_restart() -> Result<()> {
        let mut db = database();
        let reg = db.register(None, "mail".into(), "codex".into())?;
        let id = &reg.session.id;
        db.attach(
            id,
            WakeTarget::Codex {
                binary: "/test".into(),
                thread: id.clone(),
                home: None,
            },
        )?;
        db.event(LocalEvent::Subscribe {
            session: id.clone(),
            topic: "build".into(),
        })?;
        let publish = || LocalEvent::Publish {
            topic: "build".into(),
            body: "ok".into(),
        };
        let advance = |db: &Store| -> Result<()> {
            db.conn.execute_batch(
                "UPDATE reminders SET last_attempt=0; UPDATE inbox SET retry_at=0;",
            )?;
            Ok(())
        };
        for outcomes in [
            &["submitted"][..],
            &["unavailable", "unavailable", "unavailable", "unavailable"],
            &["uncertain", "uncertain"],
            &["uncertain", "unavailable"],
            &["unavailable", "uncertain", "unavailable"],
            &["unavailable", "submitted"],
            &["interrupted", "interrupted"],
        ] {
            db.reminders(id, true)?;
            let receipt = db.event(publish())?;
            db.event(publish())?;
            assert!(db.claim_wake(8)?.is_empty());
            db.reminders(id, false)?;
            for (idx, &outcome) in outcomes.iter().enumerate() {
                let batches = db.claim_wake(8)?;
                assert_eq!(batches.len(), 1, "{outcomes:?}");
                let msg = &batches[0].message;
                assert_eq!(batches[0].total, 2);
                assert_eq!(*msg, receipt["id"]);
                assert!(db.claim_wake(8)?.is_empty());
                if outcome == "interrupted" {
                    mailbox::initialize(&db.conn)?;
                } else {
                    let before = now();
                    db.finish_wake(id, msg, outcome)?;
                    if idx + 1 < outcomes.len() {
                        let due: i64 = db.conn.query_row(
                            "SELECT retry_at FROM inbox WHERE id=?",
                            [msg],
                            |r| r.get(0),
                        )?;
                        let delay = if outcome == "uncertain" {
                            60_000
                        } else {
                            15_000
                        } << idx;
                        assert!((before + delay..=now() + delay).contains(&due));
                    }
                }
                advance(&db)?;
            }
            db.reminders(id, true)?;
            db.reminders(id, false)?;
            db.attach(
                id,
                WakeTarget::Codex {
                    binary: "/test".into(),
                    thread: id.clone(),
                    home: None,
                },
            )?;
            mailbox::initialize(&db.conn)?;
            assert!(db.claim_wake(8)?.is_empty(), "{outcomes:?}");
            assert!(db.inspect(Some(id.clone()))?["sessions"][0]["next_eligible_ms"].is_null());
            db.inbox(id, &reg.execution, 100)?;
        }
        db.event(publish())?;
        let msg = db.claim_wake(8)?.remove(0).message;
        db.finish_wake(id, &msg, "unavailable")?;
        assert_eq!(
            db.inbox(id, &reg.execution, 100)?.as_array().unwrap().len(),
            15
        );
        advance(&db)?;
        assert!(db.claim_wake(8)?.is_empty());
        db.event(publish())?;
        let msg = db.claim_wake(8)?.remove(0).message;
        db.ack(id, &reg.execution, vec![msg.clone()])?;
        db.finish_wake(id, &msg, "uncertain")?;
        advance(&db)?;
        assert!(db.claim_wake(8)?.is_empty());
        Ok(())
    }

    #[test]
    fn upgrade_legacy_bindings_and_pending_mail() -> Result<()> {
        let mut db = database();
        let a = db.register(None, "a".into(), "codex".into())?;
        let b = db.register(None, "b".into(), "codex".into())?;
        let target = WakeTarget::Codex {
            binary: "/test".into(),
            thread: a.session.id.clone(),
            home: None,
        };
        db.conn.execute_batch(
            "DROP VIEW wake_candidates; ALTER TABLE inbox DROP COLUMN wake_limit; DROP TABLE reminders; DROP INDEX subscription_ids;
            ALTER TABLE event_subscriptions DROP COLUMN subscription_id;
            DROP INDEX pending_task; ALTER TABLE inbox DROP COLUMN task;
            DROP INDEX pending_subscription; DROP INDEX due_inbox;
            ALTER TABLE inbox DROP COLUMN subscription_id;
            ALTER TABLE inbox DROP COLUMN retry_at;
            ALTER TABLE inbox DROP COLUMN attempts;
            ALTER TABLE inbox DROP COLUMN last_read;",
        )?;
        db.conn.execute(
            "UPDATE sessions SET wake=?,seen=CASE WHEN id=? THEN ? ELSE 1 END",
            params![serde_json::to_string(&target)?, a.session.id, now()],
        )?;
        db.conn.execute(
            "INSERT INTO event_subscriptions VALUES(?,'build')",
            [&b.session.id],
        )?;
        db.conn.execute(
            "INSERT INTO inbox VALUES('sender','msg',?,'{}',0,'uncertain',1)",
            [&a.session.id],
        )?;
        for _ in 0..2 {
            mailbox::initialize(&db.conn)?;
        }
        assert_eq!(db.resolve_thread(&a.session.id)?, a.session.id);
        let status = db.inspect(Some(b.session.id))?;
        assert_eq!(status["sessions"][0]["attached"], false);
        assert_eq!(status["sessions"][0]["stale_subscription"], true);
        assert!(db.claim_wake(1)?.is_empty());
        assert_eq!(db.inspect(Some(a.session.id))?["sessions"][0]["pending"], 1);
        Ok(())
    }

    #[test]
    fn local_event_subscriptions_and_inbox_survive_restart() -> Result<()> {
        let root = std::env::temp_dir().join(format!("agentmesh-events-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let cleanup = (|| -> Result<()> {
            let node = iroh::SecretKey::generate().public().to_string();
            let path = root.join("mailbox.sqlite");
            let mut db = Store::open(&path, node.clone())?;
            let a = db.register(
                Some(uuid::Uuid::nil().to_string()),
                "a".into(),
                "generic".into(),
            )?;
            let b = db.register(None, "b".into(), "codex".into())?;
            let c = db.register(None, "c".into(), "generic".into())?;
            let (a_id, b_id) = (a.session.id.clone(), b.session.id.clone());
            let topic = String::from("build.finished");
            let subscribe = |session: &str| LocalEvent::Subscribe {
                session: session.into(),
                topic: topic.clone(),
            };
            assert_eq!(db.event(subscribe(&a_id))?["changed"], true);
            assert_eq!(db.event(subscribe(&a_id))?["changed"], false);
            db.event(subscribe(&b_id))?;
            db.retire(&a_id, &a.execution)?;
            db.attach(
                &b_id,
                WakeTarget::Codex {
                    binary: "/test/codex".into(),
                    thread: b_id.clone(),
                    home: None,
                },
            )?;
            let publish = || LocalEvent::Publish {
                topic: topic.clone(),
                body: "build succeeded".into(),
            };
            let receipt = db.event(publish())?;
            let event_id = receipt["id"].as_str().context("publish omitted ID")?;
            assert_eq!(receipt["recipients"].as_array().unwrap().len(), 2);
            assert_eq!(db.inbox(&c.session.id, &c.execution, 20)?, json!([]));
            let wakes = db.claim_wake(8)?;
            assert_eq!(wakes.len(), 1);
            assert_eq!(wakes[0].session, b_id);
            assert_eq!(wakes[0].message, event_id);
            assert_eq!(db.ack(&b_id, &b.execution, vec![event_id.into()])?, 1);
            assert_eq!(db.inbox(&b_id, &b.execution, 20)?, json!([]));
            assert_eq!(
                db.event(LocalEvent::Unsubscribe {
                    session: a_id.clone(),
                    topic: topic.clone()
                })?["changed"],
                true
            );
            assert_eq!(
                db.event(publish())?["recipients"],
                json!([b.session.address])
            );
            drop(db);
            let mut db = Store::open(&path, node)?;
            assert_eq!(
                db.event(LocalEvent::List { session: b_id })?["topics"],
                json!([topic])
            );
            let a = db.register(Some(a_id.clone()), "a resumed".into(), "generic".into())?;
            let inbox = db.inbox(&a_id, &a.execution, 20)?;
            assert_eq!(inbox.as_array().unwrap().len(), 1);
            assert_eq!(inbox[0]["message"]["id"], event_id);
            assert_eq!(inbox[0]["message"]["body"], "build succeeded");
            assert_eq!(inbox[0]["message"]["conversation"], "event:build.finished");
            assert_eq!(
                inbox[0]["message"]["from"],
                format!("local-event:{}", db.node)
            );
            Ok(())
        })();
        let removed = std::fs::remove_dir_all(&root);
        cleanup?;
        removed?;
        Ok(())
    }

    #[test]
    fn transport_accepts_nil_sessions_and_rejects_local_event_senders() -> Result<()> {
        let mut db = database();
        let nil = uuid::Uuid::nil().to_string();
        let recipient = db.register(Some(nil.clone()), "recipient".into(), "generic".into())?;
        let peer = iroh::SecretKey::generate().public().to_string();
        let mut message = Message {
            id: uuid::Uuid::new_v4().to_string(),
            from: format!("local-event:{peer}"),
            to: recipient.session.address,
            body: "build succeeded".into(),
            conversation: "event:build.finished".into(),
            reply_to: None,
            sent_at: now(),
        };
        assert!(db.receive(&peer, message.clone()).is_err());
        assert_eq!(db.inbox(&nil, &recipient.execution, 10)?, json!([]));
        message.from = format!("{peer}/{nil}");
        db.receive(&peer, message)?;
        assert_eq!(
            db.inbox(&nil, &recipient.execution, 10)?[0]["message"]["from"],
            format!("{peer}/{nil}")
        );
        Ok(())
    }

    #[test]
    fn req002_reject_forged_sender_and_changed_message_replay() {
        let mut db = database();
        let recipient = db
            .register(None, "recipient".into(), "generic".into())
            .unwrap();
        let sender = iroh::SecretKey::generate().public().to_string();
        let msg = Message {
            id: uuid::Uuid::new_v4().to_string(),
            from: format!("{}/{}", sender, uuid::Uuid::new_v4()),
            to: recipient.session.address,
            body: "first".into(),
            conversation: "conversation".into(),
            reply_to: None,
            sent_at: now(),
        };
        assert!(db.receive(&db.node.clone(), msg.clone()).is_err());
        db.receive(&sender, msg.clone()).unwrap();
        db.receive(&sender, msg.clone()).unwrap();
        let mut changed = msg;
        changed.body = "changed".into();
        assert!(db.receive(&sender, changed).is_err());
    }

    #[test]
    fn req003_renew_expired_execution_but_fence_retired_and_replaced() {
        let mut db = database();
        let reg = db
            .register(None, "session".into(), "generic".into())
            .unwrap();
        db.conn
            .execute("UPDATE sessions SET seen=?", [now() - 2 * LEASE_MS])
            .unwrap();
        assert!(db.authorize(&reg.session.id, &reg.execution).is_err());
        db.heartbeat(&reg.session.id, &reg.execution).unwrap();
        db.authorize(&reg.session.id, &reg.execution).unwrap();
        db.retire(&reg.session.id, &reg.execution).unwrap();
        assert!(db.heartbeat(&reg.session.id, &reg.execution).is_err());
        let successor = db
            .register(
                Some(reg.session.id.clone()),
                "successor".into(),
                "generic".into(),
            )
            .unwrap();
        assert!(db.heartbeat(&reg.session.id, &reg.execution).is_err());
        db.retire(&reg.session.id, &reg.execution).unwrap();
        db.authorize(&successor.session.id, &successor.execution)
            .unwrap();
    }

    #[test]
    fn req004_escaped_large_inbox_is_readable_in_bounded_batches() {
        let mut db = database();
        let reg = db
            .register(None, "session".into(), "generic".into())
            .unwrap();
        let node = db.node.clone();
        for _ in 0..20 {
            db.receive(
                &node,
                Message {
                    id: uuid::Uuid::new_v4().to_string(),
                    from: reg.session.address.clone(),
                    to: reg.session.address.clone(),
                    body: "\u{1}".repeat(64_000),
                    conversation: "large".into(),
                    reply_to: None,
                    sent_at: now(),
                },
            )
            .unwrap();
        }
        let mut total = 0;
        loop {
            let page = db.inbox(&reg.session.id, &reg.execution, 100).unwrap();
            assert!(serde_json::to_vec(&page).unwrap().len() < MAX_FRAME);
            let messages = page.as_array().unwrap();
            if messages.is_empty() {
                break;
            }
            total += messages.len();
            db.ack(
                &reg.session.id,
                &reg.execution,
                messages
                    .iter()
                    .map(|m| m["message"]["id"].as_str().unwrap().to_string())
                    .collect(),
            )
            .unwrap();
        }
        assert_eq!(total, 20);
    }

    #[test]
    fn req003_directory_can_page_beyond_two_hundred_sessions() {
        let mut db = database();
        for i in 0..205 {
            db.register(None, format!("session {i}"), "generic".into())
                .unwrap();
        }
        let first = db.directory(None).unwrap();
        assert_eq!(first.sessions.len(), 200);
        let second = db.directory(first.next_cursor).unwrap();
        assert_eq!(second.sessions.len(), 5);
        assert!(second.next_cursor.is_none());
        assert!(first.sessions.last().unwrap().id < second.sessions.first().unwrap().id);
    }

    #[test]
    fn req005_large_groups_list_is_paginated_under_frame_budget() {
        let mut db = database();
        let members = (0..256)
            .map(|i| {
                db.register(None, format!("member {i}"), "generic".into())
                    .unwrap()
                    .session
                    .address
            })
            .collect::<Vec<_>>();
        for i in 0..90 {
            db.group_set(&format!("group-{i:03}"), members.clone())
                .unwrap();
        }
        let mut after = None;
        let mut total = 0;
        loop {
            let page = db.groups(after).unwrap();
            assert!(serde_json::to_vec(&page).unwrap().len() < MAX_FRAME);
            let groups = page["groups"].as_array().unwrap();
            assert!(groups.len() <= 32);
            total += groups.len();
            after = page["next_cursor"].as_str().map(str::to_string);
            if after.is_none() {
                break;
            }
        }
        assert_eq!(total, 90);
    }
}
