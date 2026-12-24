//! Explicitly started, self-contained HTTP service. Never expose the daemon socket here.
mod auth;
mod blobs;
mod client;
mod items;
mod response;
mod server;
mod store;

use anyhow::{Result, ensure};
use http::StatusCode;
use std::{net::SocketAddr, path::PathBuf};
use url::Url;

#[derive(clap::Args)]
pub(super) struct Args {
    /// Origin of the share server for client commands.
    #[arg(
        long,
        global = true,
        env = "AGENTMESH_SHARE_SERVER",
        default_value = "http://127.0.0.1:8799"
    )]
    server: String,
    #[command(subcommand)]
    command: client::Command,
}

#[derive(clap::Args)]
struct Serve {
    /// Anyone who can reach this listener can publish. Use only on trusted networks.
    #[arg(long, default_value = "127.0.0.1:8799")]
    bind: SocketAddr,
    /// External HTTP(S) origin for QR codes, Host and Origin checks.
    #[arg(long)]
    public_url: Option<String>,
    /// Total storage budget for uploaded file contents, including incomplete transfers.
    #[arg(long, default_value_t = 10240, value_parser = clap::value_parser!(u64).range(1..=1048576))]
    quota_mib: u64,
}

fn origin(value: &str) -> Result<String> {
    let url = Url::parse(value)?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "expected an HTTP(S) origin without credentials or path"
    );
    Ok(url.origin().ascii_serialization())
}

pub(super) async fn run(dir: PathBuf, args: Args) -> Result<()> {
    match args.command {
        client::Command::Serve(options) => server::serve(dir, options).await,
        command => client::run(command, &origin(&args.server)?).await,
    }
}

type ApiResult<T> = Result<T, Failure>;

#[derive(Debug)]
struct Failure(StatusCode, &'static str);

const INVALID: Failure = Failure(StatusCode::BAD_REQUEST, "Invalid input");
const MISSING: Failure = Failure(StatusCode::NOT_FOUND, "Not found or expired");
const DENIED: Failure = Failure(StatusCode::FORBIDDEN, "Access denied");
const CONFLICT: Failure = Failure(StatusCode::CONFLICT, "Resource changed; refresh and retry");
const LARGE: Failure = Failure(StatusCode::PAYLOAD_TOO_LARGE, "Size limit exceeded");
const BUSY: Failure = Failure(
    StatusCode::TOO_MANY_REQUESTS,
    "Too many requests; retry later",
);
const INTERNAL: Failure = Failure(StatusCode::INTERNAL_SERVER_ERROR, "Storage unavailable");

impl From<rusqlite::Error> for Failure {
    fn from(error: rusqlite::Error) -> Self {
        if matches!(error, rusqlite::Error::QueryReturnedNoRows) {
            return MISSING;
        }
        eprintln!("share database: {error}");
        INTERNAL
    }
}
