use super::{ApiResult, DENIED, INVALID};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ring::{hmac, pbkdf2};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::num::NonZeroU32;
use uuid::Uuid;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Credentials {
    pub password: String,
    pub owner: String,
    pub instance: Option<String>,
}

pub(super) fn token() -> String {
    B64.encode(Uuid::new_v4().as_bytes())
}

pub(super) fn digest(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

// Stable across restarts and edits, distinct on slug reuse. Do not publish the
// owner digest itself: it is also used as the password salt.
pub(super) fn instance(generation: &[u8]) -> String {
    B64.encode(&Sha256::digest(generation)[..16])
}

const ROUNDS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();

pub(super) fn password_hash(password: &str, salt: &[u8]) -> ApiResult<Option<Vec<u8>>> {
    if password.len() > 256 {
        return Err(INVALID);
    }
    if password.is_empty() {
        return Ok(None);
    }
    let mut hash = vec![0; 32];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        ROUNDS,
        salt,
        password.as_bytes(),
        &mut hash,
    );
    Ok(Some(hash))
}

impl Credentials {
    // The random owner digest doubles as a unique per-item salt, never sent to readers.
    pub fn verify(&self, owner: &[u8], password: Option<&[u8]>) -> ApiResult<bool> {
        if self
            .instance
            .as_ref()
            .is_some_and(|id| *id != instance(owner))
        {
            return Err(super::CONFLICT);
        }
        if !self.owner.is_empty() && digest(&self.owner) == owner {
            return Ok(true);
        }
        if let Some(hash) = password {
            if self.password.is_empty() || self.password.len() > 256 {
                return Err(DENIED);
            }
            pbkdf2::verify(
                pbkdf2::PBKDF2_HMAC_SHA256,
                ROUNDS,
                owner,
                self.password.as_bytes(),
                hash,
            )
            .map_err(|_| DENIED)?;
        }
        Ok(false)
    }
}

// A counted open grants access to its attachments until that revision expires.
// Bind it to this generation of the item, not its potentially reusable slug.
pub(super) struct Leases(hmac::Key);

impl Leases {
    pub fn new() -> Self {
        Self(hmac::Key::new(hmac::HMAC_SHA256, Uuid::new_v4().as_bytes()))
    }

    pub fn issue(&self, generation: &[u8], revision: i64, until: i64) -> String {
        let input = format!("{}:{revision}:{until}", B64.encode(generation));
        format!(
            "{until}.{}",
            B64.encode(hmac::sign(&self.0, input.as_bytes()))
        )
    }

    pub fn check(&self, lease: &str, generation: &[u8], revision: i64) -> ApiResult<()> {
        let (until, tag) = lease.split_once('.').ok_or(DENIED)?;
        if until.parse::<i64>().map_err(|_| DENIED)? <= chrono::Utc::now().timestamp() {
            return Err(DENIED);
        }
        let input = format!("{}:{revision}:{until}", B64.encode(generation));
        hmac::verify(
            &self.0,
            input.as_bytes(),
            &B64.decode(tag).map_err(|_| DENIED)?,
        )
        .map_err(|_| DENIED)
    }
}
