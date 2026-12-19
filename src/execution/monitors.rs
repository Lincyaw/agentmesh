//! Local monitor admission shares process cleanup and shutdown with workspace
//! jobs. It has no route through the peer protocol or workspace grants.
use super::*;
use crate::{
    store::{Database, MonitorEnd},
    tasks::{Operation as Task, monitor},
};

impl Executor {
    pub async fn task(
        &self,
        db: Database,
        wake: Arc<Notify>,
        cron_changed: Arc<Notify>,
        lease: ExecutionLease,
        command: Task,
    ) -> Result<Value> {
        // Admission must finish if the caller disconnects during a database write.
        let this = self.clone();
        tokio::spawn(async move {
            let _gate = this.gate.lock().await;
            ensure!(
                !this.stopping.load(Ordering::SeqCst),
                "executor is stopping"
            );
            if let Task::MonitorStart { spec } = command {
                let input = spec.clone();
                let (receipt, fresh) = db
                    .run(move |store| store.monitor_start(&lease, &input))
                    .await?;
                if fresh {
                    let id = receipt["id"]
                        .as_str()
                        .context("missing monitor id")?
                        .to_owned();
                    let cancel = Arc::new(Notify::new());
                    this.running
                        .lock()
                        .map_err(|_| anyhow::anyhow!("job registry poisoned"))?
                        .insert(id.clone(), cancel.clone());
                    let executor = this.clone();
                    tokio::spawn(async move {
                        let files = executor.output_file(&id, "stdout").and_then(|out| {
                            executor.output_file(&id, "stderr").map(|err| (out, err))
                        });
                        let end = match files {
                            Ok((stdout, stderr)) => {
                                monitor::run(&id, spec, cancel, &db, &wake, stdout, stderr).await
                            }
                            Err(error) => MonitorEnd::failed(error),
                        };
                        let key = id.clone();
                        match db.run(move |store| store.monitor_end(&key, end)).await {
                            Ok(()) => wake.notify_one(),
                            Err(e) => eprintln!("cannot finalize monitor {id}: {e:#}"),
                        }
                        if let Ok(mut running) = executor.running.lock() {
                            running.remove(&id);
                        }
                    });
                }
                return Ok(receipt);
            }
            let executor = this.clone();
            db.run(move |store| {
                store.authorize_task(&lease)?;
                let owner = &lease.id;
                match command {
                    Task::MonitorList => store.monitor_list(owner),
                    Task::MonitorStatus { id } => store.monitor_info(owner, &id),
                    Task::MonitorOutput {
                        id,
                        stdout_cursor,
                        stderr_cursor,
                    } => {
                        let mut info = store.monitor_info(owner, &id)?;
                        let complete = !info["finished_at"].is_null();
                        info["stdout"] =
                            output(&executor.dir, &id, "stdout", stdout_cursor, complete)?;
                        info["stderr"] =
                            output(&executor.dir, &id, "stderr", stderr_cursor, complete)?;
                        Ok(info)
                    }
                    Task::MonitorCancel { id } => {
                        let info = store.monitor_cancel(owner, &id)?;
                        if info["finished_at"].is_null() {
                            executor.cancel_monitor(&id)?;
                        }
                        Ok(info)
                    }
                    Task::MonitorRemove { id } => {
                        let info = store.monitor_info(owner, &id)?;
                        ensure!(
                            !info["finished_at"].is_null(),
                            "monitor is running, cancel it before removal"
                        );
                        executor.remove_output(&id)?;
                        store.monitor_remove(owner, &id)?;
                        Ok(json!({"id":id,"removed":true}))
                    }
                    Task::CronCreate {
                        cron,
                        prompt,
                        recurring,
                    } => {
                        let receipt = store.cron_create(owner, &cron, &prompt, recurring, now())?;
                        // Signal after the write, even if the RPC caller has disconnected.
                        cron_changed.notify_one();
                        Ok(receipt)
                    }
                    Task::CronList => store.cron_list(owner),
                    Task::CronDelete { id } => {
                        let receipt = store.cron_delete(owner, &id)?;
                        cron_changed.notify_one();
                        Ok(receipt)
                    }
                    Task::MonitorStart { .. } => unreachable!(),
                }
            })
            .await
        })
        .await?
    }

    fn cancel_monitor(&self, id: &str) -> Result<()> {
        if let Some(cancel) = self
            .running
            .lock()
            .map_err(|_| anyhow::anyhow!("job registry poisoned"))?
            .get(id)
        {
            cancel.notify_one();
        }
        Ok(())
    }

    pub async fn disconnect(&self, db: &Database, id: String, execution: String) -> Result<()> {
        let _gate = self.gate.lock().await;
        let monitors = db
            .run(move |store| {
                if store.retire(&id, &execution)? {
                    store.cancel_persistent_monitors(&id)
                } else {
                    Ok(Vec::new())
                }
            })
            .await?;
        for monitor in monitors {
            self.cancel_monitor(&monitor)?;
        }
        Ok(())
    }

    pub(super) fn remove_output(&self, id: &str) -> Result<()> {
        for stream in ["stdout", "stderr"] {
            match std::fs::remove_file(self.dir.join(format!("{id}.{stream}"))) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}
