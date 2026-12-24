use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use reqwest::{Client, RequestBuilder, StatusCode, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    fs::{self, File},
    io::{self, AsyncReadExt, AsyncWrite, AsyncWriteExt},
};
use url::Url;
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Command {
    /// Start the share server.
    Serve(super::Serve),
    /// Share files or UTF-8 stdin. Set AGENTMESH_SHARE_PASSWORD to protect the share.
    Put {
        paths: Vec<PathBuf>,
        /// Defaults to files with paths, text otherwise.
        #[arg(long, value_parser = [
            "text", "url", "note", "clipboard", "board", "folder", "inbox", "files"
        ])]
        kind: Option<String>,
        #[command(flatten)]
        options: Create,
    },
    /// Share a URL. Set AGENTMESH_SHARE_PASSWORD to protect the share.
    Url {
        url: String,
        #[command(flatten)]
        options: Create,
    },
    /// Print metadata and the current revision without consuming a view.
    Info { id_or_code: String },
    /// Read raw content using AGENTMESH_SHARE_PASSWORD or AGENTMESH_SHARE_OWNER.
    Get {
        id_or_code: String,
        /// New file or destination directory. Required for multiple files.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Replace a note, clipboard or owned redirect destination with UTF-8 stdin.
    Update {
        id_or_code: String,
        /// Require this revision instead of fetching the latest one.
        #[arg(long)]
        revision: Option<u64>,
    },
    /// Append stdin to a board, or files to a folder or inbox.
    Append {
        id_or_code: String,
        paths: Vec<PathBuf>,
    },
    /// Delete a share using AGENTMESH_SHARE_OWNER from the creation receipt.
    Delete { id_or_code: String },
}

#[derive(Args)]
pub(super) struct Create {
    #[arg(long, default_value = "")]
    title: String,
    /// Lifetime in seconds or with s/m/h/d suffix (1m to 30d).
    #[arg(long, default_value = "1d", value_parser = lifetime)]
    expire: u64,
    /// Allow one view (text, URL or files only).
    #[arg(long, conflicts_with = "max_views")]
    once: bool,
    /// View limit for text, URL or files (0 means unlimited).
    #[arg(long)]
    max_views: Option<u64>,
    /// Custom link ID, 4–48 letters, digits, underscores or hyphens.
    #[arg(long)]
    slug: Option<String>,
    /// Also issue a six-digit pickup code.
    #[arg(long)]
    pickup: bool,
}

fn lifetime(input: &str) -> Result<u64, &'static str> {
    let (number, factor) = match input.as_bytes().last() {
        Some(b's') => (&input[..input.len() - 1], 1),
        Some(b'm') => (&input[..input.len() - 1], 60),
        Some(b'h') => (&input[..input.len() - 1], 3600),
        Some(b'd') => (&input[..input.len() - 1], 86400),
        _ => (input, 1),
    };
    number
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(factor))
        .filter(|n| (60..=2_592_000).contains(n))
        .ok_or("expected 1m to 30d, e.g. 1h")
}

fn is_code(s: &str) -> bool {
    s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit())
}

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn check_name(name: &str) -> Result<()> {
    ensure!(
        !matches!(name, "" | "." | "..")
            && !name.contains(['/', '\\', ':'])
            && !name.chars().any(char::is_control),
        "unsafe file name"
    );
    Ok(())
}

async fn stdin_text() -> Result<String> {
    let mut text = String::new();
    let limit = super::items::TEXT_LIMIT;
    io::stdin()
        .take(limit as u64 + 1)
        .read_to_string(&mut text)
        .await?;
    ensure!(
        text.len() <= limit,
        "text exceeds 1 MiB; send a file instead"
    );
    Ok(text)
}

#[derive(Deserialize, Serialize)]
struct Blob {
    id: String,
    name: String,
    size: u64,
}

#[derive(Deserialize)]
struct Item {
    kind: String,
    content: String,
    files: Vec<Blob>,
    access: String,
}

struct Api<'a> {
    http: Client,
    base: &'a str,
    auth: Value,
}

impl<'a> Api<'a> {
    fn new(server: &'a str) -> Result<Self> {
        // The standalone CLI does not start iroh, which normally selects a TLS provider.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut auth = json!({});
        for (key, var) in [
            ("password", "AGENTMESH_SHARE_PASSWORD"),
            ("owner", "AGENTMESH_SHARE_OWNER"),
        ] {
            if let Some(value) = env::var_os(var) {
                let value = value
                    .to_str()
                    .with_context(|| format!("{var} must be UTF-8"))?;
                if !value.is_empty() {
                    auth[key] = json!(value);
                }
            }
        }
        Ok(Self {
            http: Client::builder()
                .redirect(Policy::none())
                .read_timeout(Duration::from_secs(60))
                .build()?,
            base: server.trim_end_matches('/'),
            auth,
        })
    }

    async fn request(&self, request: RequestBuilder) -> Result<Value> {
        let response = request.send().await.map_err(reqwest::Error::without_url)?;
        let status = response.status();
        if status == StatusCode::NO_CONTENT {
            return Ok(json!({"ok": true}));
        }
        let body = response.json::<Value>().await;
        if !status.is_success() {
            let mut message = body
                .ok()
                .and_then(|v| v["error"].as_str().map(str::to_owned))
                .unwrap_or_default();
            for key in ["owner", "password"] {
                if let Some(secret) = self.auth[key].as_str() {
                    message = message.replace(secret, "[redacted]");
                }
            }
            bail!("share server: {status} {message}");
        }
        body.context("invalid share server response")
    }

    async fn resolve(&self, mut id: String) -> Result<String> {
        if is_code(&id) {
            let pick = self.http.post(format!("{}/api/pick", self.base));
            let value = self.request(pick.json(&json!({"code": id}))).await?;
            id = value["id"].as_str().context("missing share ID")?.to_owned();
        }
        ensure!(valid_id(&id), "invalid share ID");
        Ok(id)
    }

    async fn open(&self, id: &str, instance: &Value) -> Result<Item> {
        let open = self.http.post(format!("{}/api/items/{id}/open", self.base));
        let mut auth = self.auth.clone();
        auth["instance"] = instance.clone();
        serde_json::from_value(self.request(open.json(&auth)).await?)
            .map_err(|_| anyhow::anyhow!("invalid share item"))
    }

    async fn info(&self, id: &str) -> Result<Value> {
        self.request(self.http.get(format!("{}/api/items/{id}", self.base)))
            .await
    }

    async fn upload(&self, paths: &[PathBuf]) -> Result<Vec<Blob>> {
        const CHUNK: u64 = super::blobs::CHUNK as u64;
        let mut blobs = Vec::new();
        for path in paths {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .context("expected a UTF-8 file name")?;
            check_name(name)?;
            let mut file = File::open(path)
                .await
                .with_context(|| format!("open {}", path.display()))?;
            let meta = file.metadata().await?;
            ensure!(
                meta.is_file(),
                "expected a regular file: {}",
                path.display()
            );
            let size = meta.len();
            let id = Uuid::new_v4().simple().to_string();
            let url = format!("{}/api/blobs/{id}", self.base);
            let mut offset = 0;
            loop {
                let len = CHUNK.min(size - offset);
                let mut data = vec![0; len as usize];
                file.read_exact(&mut data).await?;
                let put = self.http.put(format!("{url}?offset={offset}")).body(data);
                let first = put.try_clone().context("cannot copy upload")?;
                let reply = match self.request(first).await {
                    Ok(reply) => reply,
                    Err(err) if err.is::<reqwest::Error>() => {
                        // A lost response may mean the server already committed the chunk.
                        let state = self.request(self.http.get(&url)).await?;
                        if state["offset"] == offset {
                            self.request(put).await?
                        } else {
                            state
                        }
                    }
                    Err(err) => return Err(err),
                };
                offset += len;
                ensure!(reply["offset"] == offset, "unexpected upload offset");
                if offset == size {
                    break;
                }
            }
            blobs.push(Blob {
                id,
                name: name.into(),
                size,
            });
        }
        Ok(blobs)
    }

    async fn create(
        &self,
        kind: &str,
        content: String,
        paths: &[PathBuf],
        opts: Create,
    ) -> Result<Value> {
        let limit = if opts.once {
            1
        } else {
            opts.max_views.unwrap_or(0)
        };
        ensure!(
            limit == 0 || matches!(kind, "text" | "url" | "files"),
            "view limits require text, url or files"
        );
        let mut body = json!({
            "kind": kind, "content": content, "title": opts.title,
            "ttl": opts.expire, "pickup": opts.pickup,
        });
        if let Some(slug) = opts.slug {
            ensure!(super::items::valid_slug(&slug), "invalid slug");
            body["slug"] = json!(slug);
        }
        if limit > 0 {
            body["max_views"] = json!(limit);
        }
        if let Some(password) = self.auth.get("password") {
            body["password"] = password.clone();
        }
        body["files"] = json!(self.upload(paths).await?);
        let create = self.http.post(format!("{}/api/items", self.base));
        let mut receipt = self.request(create.json(&body)).await?;
        let id = receipt["id"]
            .as_str()
            .filter(|id| valid_id(id))
            .context("invalid share ID")?;
        let url = format!("{}/{id}", self.base);
        let preview = format!("{}/p/{id}", self.base);
        receipt["url"] = json!(url);
        receipt["preview"] = json!(preview);
        Ok(receipt)
    }

    async fn edit(
        &self,
        id: String,
        revision: Option<u64>,
        append: bool,
        paths: &[PathBuf],
    ) -> Result<Value> {
        let id = self.resolve(id).await?;
        let info = self.info(&id).await?;
        let kind = info["kind"].as_str().context("missing kind")?;
        let instance = info["instance"]
            .as_str()
            .context("missing share instance")?;
        if let Ok(expected) = env::var("AGENTMESH_SHARE_INSTANCE") {
            ensure!(
                expected == instance,
                "this link now points to another share"
            );
        }
        match (append, kind, paths.is_empty()) {
            (false, "note" | "clipboard", true)
            | (true, "board", true)
            | (true, "inbox" | "folder", false) => (),
            (false, "url", true) => ensure!(
                self.auth.get("owner").is_some(),
                "set AGENTMESH_SHARE_OWNER to update a URL"
            ),
            _ => bail!("operation or input does not match share kind"),
        }
        let revision = revision
            .or_else(|| info["revision"].as_u64())
            .context("missing revision")?;
        let mut body = self.auth.clone();
        body["revision"] = json!(revision);
        body["instance"] = json!(instance);
        if append {
            body["request_id"] = json!(Uuid::new_v4().simple().to_string());
        }
        if paths.is_empty() {
            body["content"] = json!(stdin_text().await?);
        } else {
            body["files"] = json!(self.upload(paths).await?);
        }
        let patch = || {
            self.http
                .patch(format!("{}/api/items/{id}", self.base))
                .json(&body)
        };
        match self.request(patch()).await {
            Err(err) if append && err.is::<reqwest::Error>() => self.request(patch()).await,
            result => result,
        }
    }

    async fn get(&self, id: String, output: Option<PathBuf>) -> Result<()> {
        let id = self.resolve(id).await?;
        let info = self.info(&id).await?;
        ensure!(
            info["kind"] != "sealed",
            "open the full encrypted link in a browser"
        );
        // Fail before consuming a one-view link if the output cannot hold the result.
        if info["file_count"].as_u64().unwrap_or(0) > 1 {
            output_dir(output.as_deref()).await?;
        } else if let Some(path) = &output {
            let accepts_dir = matches!(info["kind"].as_str(), Some("files" | "folder" | "inbox"));
            ensure!(
                !fs::try_exists(path).await? || (accepts_dir && path.is_dir()),
                "output already exists: {}",
                path.display()
            );
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                ensure!(
                    parent.is_dir(),
                    "output directory missing: {}",
                    parent.display()
                );
            }
        }
        let item = self.open(&id, &info["instance"]).await?;
        if !matches!(item.kind.as_str(), "files" | "folder" | "inbox") {
            let mut out = destination(output.as_deref()).await?;
            out.write_all(item.content.as_bytes()).await?;
            out.flush().await?;
            return Ok(());
        }
        ensure!(!item.files.is_empty(), "no visible files");
        for blob in &item.files {
            check_name(&blob.name)?;
            ensure!(valid_id(&blob.id), "invalid file ID");
        }
        if item.files.len() > 1 {
            // The count is intentionally hidden from non-owners of an inbox.
            output_dir(output.as_deref()).await?;
        }
        let directory = output.as_deref().filter(|p| p.is_dir());
        for blob in item.files {
            let mut url = Url::parse(&format!("{}/d/{id}/{}", self.base, blob.id))?;
            url.query_pairs_mut().append_pair("access", &item.access);
            let mut response = self
                .http
                .get(url)
                .send()
                .await
                .map_err(reqwest::Error::without_url)?;
            ensure!(
                response.status().is_success(),
                "download failed: {}",
                response.status()
            );
            let mut out = match directory {
                Some(dir) => unique_file(dir, &blob.name).await?,
                None => destination(output.as_deref()).await?,
            };
            let mut left = blob.size;
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(reqwest::Error::without_url)?
            {
                left = left
                    .checked_sub(chunk.len() as u64)
                    .context("oversized download")?;
                out.write_all(&chunk).await?;
            }
            ensure!(left == 0, "incomplete download");
            out.flush().await?;
        }
        Ok(())
    }
}

async fn output_dir(dir: Option<&Path>) -> Result<()> {
    let dir = dir.context("multiple files require -o DIRECTORY")?;
    if !fs::try_exists(dir).await? {
        fs::create_dir(dir).await?;
    }
    ensure!(dir.is_dir(), "multiple files require -o DIRECTORY");
    Ok(())
}

async fn unique_file(dir: &Path, name: &str) -> Result<Box<dyn AsyncWrite + Unpin + Send>> {
    let mut path = dir.join(name);
    for n in 1..=1024 {
        match File::create_new(&path).await {
            Ok(file) => return Ok(Box::new(file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                path = dir.join(format!("{n}-{name}"));
            }
            Err(e) => return Err(e).with_context(|| format!("create {}", path.display())),
        }
    }
    bail!("too many filename collisions for {name}")
}

async fn destination(path: Option<&Path>) -> Result<Box<dyn AsyncWrite + Unpin + Send>> {
    match path {
        None => Ok(Box::new(io::stdout())),
        Some(path) => {
            let file = File::create_new(path)
                .await
                .with_context(|| format!("create {}", path.display()))?;
            Ok(Box::new(file))
        }
    }
}

pub(super) async fn run(command: Command, server: &str) -> Result<()> {
    let api = Api::new(server)?;
    let receipt = match command {
        Command::Serve(_) => unreachable!("serve is dispatched separately"),
        Command::Put {
            paths,
            kind,
            options,
        } => {
            let default = if paths.is_empty() { "text" } else { "files" };
            let kind = kind.as_deref().unwrap_or(default);
            let content = match kind {
                "inbox" if !paths.is_empty() => bail!("create an empty inbox, then append files"),
                "folder" | "inbox" => String::new(),
                "files" if paths.is_empty() => bail!("files requires at least one path"),
                "files" => String::new(),
                _ if !paths.is_empty() => bail!("paths require files, folder or inbox"),
                "url" => stdin_text().await?.trim().to_owned(),
                _ => stdin_text().await?,
            };
            api.create(kind, content, &paths, options).await?
        }
        Command::Url { url, options } => api.create("url", url, &[], options).await?,
        Command::Info { id_or_code } => api.info(&api.resolve(id_or_code).await?).await?,
        Command::Get { id_or_code, output } => return api.get(id_or_code, output).await,
        Command::Update {
            id_or_code,
            revision,
        } => api.edit(id_or_code, revision, false, &[]).await?,
        Command::Append { id_or_code, paths } => api.edit(id_or_code, None, true, &paths).await?,
        Command::Delete { id_or_code } => {
            let owner = api
                .auth
                .get("owner")
                .context("set AGENTMESH_SHARE_OWNER to delete a share")?;
            let id = api.resolve(id_or_code).await?;
            let delete = api.http.delete(format!("{}/api/items/{id}", api.base));
            api.request(delete.json(&json!({"owner": owner}))).await?
        }
    };
    println!("{}", serde_json::to_string_pretty(&receipt)?);
    Ok(())
}
