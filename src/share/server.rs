use super::{
    ApiResult, BUSY, CONFLICT, DENIED, Failure, INTERNAL, INVALID, LARGE, MISSING, Serve,
    auth::Leases,
    blobs, items, origin,
    response::{self, Reply, body, json},
    store::Store,
};
use anyhow::{Result, ensure};
use http::{Request, StatusCode, header};
use http_body_util::{BodyExt, Limited};
use hyper::{
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    convert::Infallible,
    net::IpAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::Semaphore, time::timeout};

struct State {
    store: Store,
    quota: i64,
    origin: String,
    leases: Leases,
    signals: Mutex<HashMap<String, (Instant, Bytes)>>,
    attempts: Mutex<HashMap<IpAddr, (Instant, u32)>>,
}

impl State {
    fn check_origin(&self, req: &Request<Incoming>) -> ApiResult<()> {
        let host = req
            .headers()
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .ok_or(DENIED)?;
        let (scheme, authority) = self.origin.split_once("://").ok_or(INTERNAL)?;
        let local = authority
            .strip_prefix("127.0.0.1:")
            .is_some_and(|port| host == format!("localhost:{port}"));
        if (!host.eq_ignore_ascii_case(authority) && !local)
            || req
                .headers()
                .get(header::ORIGIN)
                .is_some_and(|h| h != format!("{scheme}://{host}").as_str())
        {
            return Err(DENIED);
        }
        Ok(())
    }

    fn check_attempts(&self, ip: IpAddr, failed: bool) -> ApiResult<()> {
        let mut attempts = self.attempts.lock().map_err(|_| INTERNAL)?;
        if failed {
            let entry = attempts.entry(ip).or_insert((Instant::now(), 0));
            entry.1 += 1;
        } else if attempts
            .get(&ip)
            .is_some_and(|(at, n)| at.elapsed().as_secs() < 60 && *n >= 10)
        {
            return Err(BUSY);
        }
        Ok(())
    }

    fn signal(&self, path: String, data: Option<Bytes>) -> ApiResult<Reply> {
        let mut signals = self.signals.lock().map_err(|_| INTERNAL)?;
        signals.retain(|_, (at, _)| at.elapsed().as_secs() < 300);
        if let Some(bytes) = data {
            if signals.contains_key(&path) {
                return Err(CONFLICT);
            }
            if signals.len() >= 512 {
                return Err(BUSY);
            }
            signals.insert(path, (Instant::now(), bytes));
            let mut res = json(json!({"ok":true}));
            *res.status_mut() = StatusCode::CREATED;
            Ok(res)
        } else {
            Ok(body(
                "application/json",
                signals.get(&path).ok_or(MISSING)?.1.clone(),
            ))
        }
    }
}

pub(super) async fn serve(dir: PathBuf, args: Serve) -> Result<()> {
    let listener = TcpListener::bind(args.bind).await?;
    let addr = listener.local_addr()?;
    ensure!(
        !addr.ip().is_unspecified() || args.public_url.is_some(),
        "set --public-url to the address clients use when binding all interfaces"
    );
    let base = origin(&args.public_url.unwrap_or_else(|| format!("http://{addr}")))?;
    let state = Arc::new(State {
        store: Store::open(dir)?,
        quota: args.quota_mib as i64 * 1024 * 1024,
        origin: base,
        leases: Leases::new(),
        signals: Mutex::default(),
        attempts: Mutex::default(),
    });
    let gc = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            if let Err(err) = gc.store.collect().await {
                eprintln!("share cleanup: {err:?}");
            }
            if let Ok(mut attempts) = gc.attempts.lock() {
                attempts.retain(|_, (at, _)| at.elapsed().as_secs() < 60);
            }
            if let Ok(mut signals) = gc.signals.lock() {
                signals.retain(|_, (at, _)| at.elapsed().as_secs() < 300);
            }
        }
    });
    println!("{}", json!({"listening":addr,"url":state.origin}));
    let slots = Arc::new(Semaphore::new(64));
    loop {
        let slot = slots.clone().acquire_owned().await?;
        let (stream, peer) = listener.accept().await?;
        let state = state.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let service = service_fn(move |req| {
                let state = state.clone();
                async move {
                    let result = route(state, peer.ip(), req).await;
                    Ok::<_, Infallible>(response::finish(result))
                }
            });
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(15))
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

async fn bytes(req: Request<Incoming>, limit: usize) -> ApiResult<Bytes> {
    timeout(
        Duration::from_secs(90),
        Limited::new(req.into_body(), limit).collect(),
    )
    .await
    .map_err(|_| Failure(StatusCode::REQUEST_TIMEOUT, "Request timed out"))?
    .map(|b| b.to_bytes())
    .map_err(|_| LARGE)
}

async fn payload<T: DeserializeOwned>(req: Request<Incoming>) -> ApiResult<T> {
    serde_json::from_slice(&bytes(req, 2 * 1024 * 1024).await?).map_err(|_| INVALID)
}

fn page() -> Reply {
    body("text/html; charset=utf-8", include_str!("web/index.html"))
}

async fn route(state: Arc<State>, ip: IpAddr, req: Request<Incoming>) -> ApiResult<Reply> {
    state.check_origin(&req)?;
    let path = req.uri().path().to_owned();
    let parts: Vec<_> = path.strip_prefix('/').ok_or(INVALID)?.split('/').collect();
    let method = req.method().clone();
    let db = state.store.clone();
    let reply = match (method.as_str(), parts.as_slice()) {
        ("HEAD" | "GET", [""]) | ("GET", ["p", _]) => page(),
        ("GET", ["app.js"]) => body("text/javascript; charset=utf-8", include_str!("web/app.js")),
        ("GET", ["upload.js"]) => body(
            "text/javascript; charset=utf-8",
            include_str!("web/upload.js"),
        ),
        ("GET", ["sealed.js"]) => body(
            "text/javascript; charset=utf-8",
            include_str!("web/sealed.js"),
        ),
        ("GET", ["style.css"]) => body("text/css", include_str!("web/style.css")),
        ("GET", ["direct"]) => body("text/html; charset=utf-8", include_str!("web/direct.html")),
        ("GET", ["direct.js"]) => body(
            "text/javascript; charset=utf-8",
            include_str!("web/direct.js"),
        ),
        ("GET", ["direct.css"]) => body("text/css", include_str!("web/direct.css")),
        ("GET", ["api", "qr", id]) if items::valid_slug(id) => {
            response::qr(format!("{}/{id}", state.origin))?
        }
        ("GET" | "PUT", ["api", "signal", id, "offer" | "answer"]) if blobs::valid_id(id) => {
            let data = if method == "PUT" {
                Some(bytes(req, 65536).await?)
            } else {
                None
            };
            state.signal(path, data)?
        }
        ("GET", ["api", "blobs", id]) => {
            let id = id.to_string();
            let offset = db.call(move |db| blobs::offset(db, &id)).await?;
            json(json!({"offset":offset}))
        }
        ("PUT", ["api", "blobs", id]) => {
            let id = id.to_string();
            let start = req
                .uri()
                .query()
                .and_then(|q| q.strip_prefix("offset="))
                .and_then(|v| v.parse().ok())
                .ok_or(INVALID)?;
            let data = bytes(req, blobs::CHUNK).await?;
            let offset = db
                .call(move |db| blobs::append(db, &id, start, data, state.quota))
                .await?;
            json(json!({"offset":offset}))
        }
        ("POST", ["api", "pick"]) => {
            state.check_attempts(ip, false)?;
            let value: Value = payload(req).await?;
            let result = db
                .call(move |db| items::pick(db, value["code"].as_str().ok_or(INVALID)?))
                .await;
            if result.is_err() {
                state.check_attempts(ip, true)?;
            }
            json(result?)
        }
        ("POST", ["api", "items"]) => {
            let input = payload(req).await?;
            json(db.call(move |db| items::create(db, input)).await?)
        }
        ("GET", ["api", "items", id]) => {
            let id = id.to_string();
            json(db.call(move |db| items::metadata(db, &id)).await?)
        }
        ("POST", ["api", "items", id, "open" | "sync"])
        | ("PATCH" | "DELETE", ["api", "items", id]) => {
            state.check_attempts(ip, false)?;
            let id = id.to_string();
            let shared = state.clone();
            let result = match method.as_str() {
                "POST" => {
                    let mode = if parts[3] == "sync" {
                        items::Read::Sync
                    } else {
                        items::Read::Open
                    };
                    let auth = payload(req).await?;
                    db.call(move |db| items::open(db, &id, auth, &shared.leases, mode))
                        .await
                }
                "PATCH" => {
                    let edit = payload(req).await?;
                    db.call(move |db| items::edit(db, &id, edit)).await
                }
                _ => {
                    let auth = payload(req).await?;
                    db.call(move |db| items::delete(db, &id, auth)).await
                }
            };
            if matches!(result, Err(Failure(StatusCode::FORBIDDEN, _))) {
                state.check_attempts(ip, true)?;
            }
            json(result?)
        }
        ("GET", ["r", id]) | ("GET", ["d", id, _]) => {
            let id = id.to_string();
            let file = parts.get(2).map(|s| s.to_string());
            let ticket = req
                .uri()
                .query()
                .and_then(|q| q.strip_prefix("access="))
                .map(String::from);
            let (id, data) = db
                .call(move |db| {
                    let data = items::download(
                        db,
                        &id,
                        file.as_deref(),
                        ticket.as_deref(),
                        &state.leases,
                    )?;
                    Ok((id, data))
                })
                .await?;
            response::download(db, id, data)?
        }
        ("GET", [id]) if items::valid_slug(id) => {
            let id = id.to_string();
            match db.call(move |db| items::redirect(db, &id)).await? {
                Some(url) => response::redirect(url)?,
                None => page(),
            }
        }
        _ => return Err(MISSING),
    };
    Ok(reply)
}
