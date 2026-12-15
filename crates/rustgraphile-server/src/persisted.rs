//! Persisted-query allow-list. When it is set, only queries whose SHA-256 digest is
//! listed can run; ad-hoc query text is refused.

use std::collections::HashMap;

use sha2::{Digest, Sha256};

/// Stored queries keyed by the lowercase hex SHA-256 digest of their text.
#[derive(Debug, Clone, Default)]
pub struct PersistedQueries {
    by_hash: HashMap<String, String>,
}

impl PersistedQueries {
    /// Parses a JSON object that maps digests to query text. Each digest must match its text,
    /// so a stale or mistyped entry fails at startup rather than at request time.
    pub fn from_json(json: &str) -> Result<Self, String> {
        let entries: HashMap<String, String> = serde_json::from_str(json)
            .map_err(|err| format!("invalid persisted query file: {err}"))?;
        let mut by_hash = HashMap::new();
        for (hash, query) in entries {
            let expected = digest(&query);
            if hash.to_ascii_lowercase() != expected {
                return Err(format!(
                    "persisted query {hash} does not match its text (its digest is {expected})"
                ));
            }
            by_hash.insert(expected, query);
        }
        Ok(Self { by_hash })
    }

    /// The query text for a digest, if it is allow-listed.
    pub fn get(&self, hash: &str) -> Option<&str> {
        self.by_hash
            .get(&hash.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.by_hash.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_hash.is_empty()
    }
}

/// The lowercase hex SHA-256 digest of `text`, as clients send it in `persistedQuery`.
pub fn digest(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_queries_under_their_digest() {
        let text = "{ allUsers { totalCount } }";
        let json = serde_json::json!({ digest(text): text }).to_string();
        let store = PersistedQueries::from_json(&json).expect("valid file");
        assert_eq!(store.len(), 1);
        assert_eq!(store.get(&digest(text).to_uppercase()), Some(text));
        assert_eq!(store.get("0000"), None);
    }

    #[test]
    fn rejects_entries_whose_digest_does_not_match() {
        let json = r#"{ "abc": "{ allUsers { totalCount } }" }"#;
        assert!(PersistedQueries::from_json(json).is_err());
    }
}
