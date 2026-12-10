//! The token that names one request's `progress` stream.
//!
//! A client generates a token, subscribes to it (WebSocket `observe`) and
//! sends it with its request (`X-Context-Observe`). The daemon delivers that
//! request's `progress` events only to the subscriber that named the token,
//! so wire ids, which clients choose or leave out, never identify a request.
//! The token is a capability: whoever cannot guess it cannot see the
//! request's progress.

use std::{
    fmt,
    io::Read,
};

/// HTTP header carrying the token with a request.
pub const OBSERVE_HEADER: &str = "x-context-observe";

const MIN_LEN: usize = 16;
const MAX_LEN: usize = 64;

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ObserveToken(String);

impl ObserveToken {
    /// 128 random bits as hex.
    pub fn generate() -> Self {
        let mut bytes = [0u8; 16];
        let filled = std::fs::File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(&mut bytes))
            .is_ok();
        if !filled {
            use std::hash::{
                BuildHasher,
                Hasher,
            };
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default();
            for chunk in bytes.chunks_mut(8) {
                let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
                hasher.write_u128(nanos);
                chunk.copy_from_slice(&hasher.finish().to_le_bytes()[..chunk.len()]);
            }
        }
        Self(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    /// A token received from a client: 16 to 64 characters of
    /// `[A-Za-z0-9_-]`, so that short, guessable names are refused.
    pub fn parse(text: &str) -> Result<Self, String> {
        let valid = (MIN_LEN..=MAX_LEN).contains(&text.len())
            && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(format!(
                "an observe token has {MIN_LEN} to {MAX_LEN} characters of A-Z, a-z, 0-9, '_' and '-'"
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ObserveToken {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        f.write_str("ObserveToken(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_tokens_are_distinct_and_valid() {
        let (a, b) = (ObserveToken::generate(), ObserveToken::generate());
        assert_ne!(a, b);
        assert_eq!(ObserveToken::parse(a.as_str()).unwrap(), a);
    }

    #[test]
    fn short_or_odd_tokens_are_refused() {
        for text in ["", "7", "abcdefghijklmno", "abcdefghijklmnop qrs", &"a".repeat(65)] {
            assert!(ObserveToken::parse(text).is_err(), "{text:?}");
        }
        assert!(ObserveToken::parse("abcdefghijklmnop").is_ok());
    }
}
