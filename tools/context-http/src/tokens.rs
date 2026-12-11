//! Per-client tokens of the public listeners (plan §5.6, §5.10).
//!
//! A token is a name, a set of permissions and a secret value that is
//! shown once. Only the SHA-256 of the value is kept, in the daemon's
//! memory, so no file holds a token and a restart forgets them all.

use std::{
    io::Read,
    sync::Arc,
};

use context_api::{
    ErrorKind,
    ErrorResponse,
    TokenEntry,
    TokenPermission,
};
use sha2::{
    Digest,
    Sha256,
};
use tokio_util::sync::CancellationToken;

use crate::routes::{
    constant_time_eq,
    error,
};

type Hash = [u8; 32];

fn hash(value: &str) -> Hash {
    Sha256::digest(value.as_bytes()).into()
}

/// A fresh token value: 192 random bits as hex.
pub(crate) fn generate() -> String {
    let mut bytes = [0u8; 24];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok();
    assert!(filled, "no source of randomness for a token");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// An issued token: what a request authenticated by it may do.
pub(crate) struct Grant {
    pub name: String,
    hash: Hash,
    permissions: Vec<TokenPermission>,
    /// Cancelled when the token is revoked: its WebSockets close.
    revoked: CancellationToken,
}

impl Grant {
    pub fn revoked(&self) -> &CancellationToken {
        &self.revoked
    }

    /// `Forbidden` unless the token is not revoked and has `needed` (none:
    /// only a valid token is needed).
    pub fn require(
        &self,
        needed: Option<TokenPermission>,
    ) -> Result<(), ErrorResponse> {
        if self.revoked.is_cancelled() {
            return Err(error(ErrorKind::Forbidden, "the token was revoked"));
        }
        let Some(needed) = needed else { return Ok(()) };
        if !self.permissions.contains(&needed) {
            let name = match needed {
                TokenPermission::Query => "query",
                TokenPermission::Write => "write",
                TokenPermission::Delete => "delete",
            };
            return Err(error(
                ErrorKind::Forbidden,
                format!("the token '{}' lacks the {name} permission", self.name),
            ));
        }
        Ok(())
    }
}

/// What a presented credential is.
pub(crate) enum Lookup {
    Token(Arc<Grant>),
    /// The value of a token that was revoked.
    Revoked,
    Unknown,
}

/// The tokens of a daemon.
#[derive(Default)]
pub(crate) struct Tokens {
    active: Vec<Arc<Grant>>,
    revoked: Vec<Hash>,
}

impl Tokens {
    /// Add a token; `name` must be new.
    pub fn issue(
        &mut self,
        name: &str,
        permissions: &[TokenPermission],
        value: &str,
    ) -> Result<Arc<Grant>, ErrorResponse> {
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(error(ErrorKind::InvalidInput, "a token needs a name without control characters"));
        }
        if permissions.is_empty() {
            return Err(error(
                ErrorKind::InvalidInput,
                "a token needs permissions: query, write and/or delete",
            ));
        }
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(error(
                ErrorKind::InvalidInput,
                "a token value must be non-empty printable ASCII without spaces",
            ));
        }
        if self.active.iter().any(|grant| grant.name == name) {
            return Err(error(ErrorKind::AlreadyExists, format!("a token named '{name}' exists")));
        }
        let hash = hash(value);
        if self.active.iter().any(|grant| grant.hash == hash) {
            return Err(error(ErrorKind::AlreadyExists, "another token has this value"));
        }
        self.revoked.retain(|revoked| *revoked != hash);
        let mut permissions = permissions.to_vec();
        permissions.sort_by_key(|permission| match permission {
            TokenPermission::Query => 0,
            TokenPermission::Write => 1,
            TokenPermission::Delete => 2,
        });
        permissions.dedup();
        let grant = Arc::new(Grant {
            name: name.to_string(),
            hash,
            permissions,
            revoked: CancellationToken::new(),
        });
        self.active.push(grant.clone());
        Ok(grant)
    }

    /// Match a credential against the token hashes.
    pub fn find(
        &self,
        credential: &str,
    ) -> Lookup {
        let presented = hash(credential);
        if let Some(grant) = self.active.iter().find(|grant| constant_time_eq(&grant.hash, &presented)) {
            return Lookup::Token(grant.clone());
        }
        if self.revoked.iter().any(|revoked| constant_time_eq(revoked, &presented)) {
            return Lookup::Revoked;
        }
        Lookup::Unknown
    }

    /// Remove the token `name`: it and its WebSockets stop working.
    pub fn revoke(
        &mut self,
        name: &str,
    ) -> Option<Arc<Grant>> {
        let index = self.active.iter().position(|grant| grant.name == name)?;
        let grant = self.active.remove(index);
        grant.revoked.cancel();
        self.revoked.push(grant.hash);
        Some(grant)
    }

    pub fn entries(&self) -> Vec<TokenEntry> {
        self.active
            .iter()
            .map(|grant| TokenEntry {
                name: grant.name.clone(),
                permissions: grant.permissions.clone(),
            })
            .collect()
    }
}
