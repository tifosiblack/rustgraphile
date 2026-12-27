//! Bearer-token authentication. HMAC tokens are checked against the shared secret, and asymmetric
//! tokens (RSA, PSS, EC and EdDSA) against the keys of a JWKS. Verified claims become `jwt.claims.*`
//! settings for the request's transaction.

use std::sync::RwLock;
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};

pub type Claims = serde_json::Map<String, serde_json::Value>;

/// Minimum time between two JWKS fetches triggered by an unknown key ID.
const REFRESH_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AuthError {
    #[error("Authorization header must be `Bearer <token>`")]
    Malformed,
    #[error("bearer tokens are not accepted: no JWT secret or JWKS is configured")]
    NotConfigured,
    #[error("token algorithm `{0:?}` is not accepted")]
    AlgorithmNotAllowed(Algorithm),
    #[error("no key matches this token")]
    UnknownKey,
    #[error("invalid token: {0}")]
    Invalid(String),
}

/// The keys of a JWKS, from a file, or from a URL that is fetched again when a token names an
/// unknown key.
#[derive(Debug)]
pub struct JwksSource {
    url: Option<String>,
    keys: RwLock<JwkSet>,
    fetched: RwLock<Instant>,
}

impl JwksSource {
    pub fn from_file(path: &str) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|err| format!("{path}: {err}"))?;
        let keys: JwkSet =
            serde_json::from_str(&text).map_err(|err| format!("{path}: invalid JWKS: {err}"))?;
        Ok(Self {
            url: None,
            keys: RwLock::new(keys),
            fetched: RwLock::new(Instant::now()),
        })
    }

    pub async fn from_url(url: &str) -> Result<Self, String> {
        let keys = fetch(url).await?;
        Ok(Self {
            url: Some(url.to_owned()),
            keys: RwLock::new(keys),
            fetched: RwLock::new(Instant::now()),
        })
    }

    /// The key a token names. The JWKS is fetched again first when the key is unknown and the last
    /// fetch is older than [`REFRESH_INTERVAL`].
    async fn key(&self, kid: Option<&str>) -> Result<DecodingKey, AuthError> {
        if let Some(key) = self.find(kid)? {
            return Ok(key);
        }
        let Some(url) = &self.url else {
            return Err(AuthError::UnknownKey);
        };
        let stale = self
            .fetched
            .read()
            .map(|at| at.elapsed() >= REFRESH_INTERVAL)
            .unwrap_or(true);
        if !stale {
            return Err(AuthError::UnknownKey);
        }
        let keys = fetch(url).await.map_err(AuthError::Invalid)?;
        *self.keys.write().unwrap_or_else(|e| e.into_inner()) = keys;
        *self.fetched.write().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        self.find(kid)?.ok_or(AuthError::UnknownKey)
    }

    fn find(&self, kid: Option<&str>) -> Result<Option<DecodingKey>, AuthError> {
        let keys = self.keys.read().unwrap_or_else(|e| e.into_inner());
        let jwk = match kid {
            Some(kid) => keys
                .keys
                .iter()
                .find(|k| k.common.key_id.as_deref() == Some(kid)),
            // A token without a key ID is verified only when the set has a single key.
            None if keys.keys.len() == 1 => keys.keys.first(),
            None => None,
        };
        match jwk {
            Some(jwk) => DecodingKey::from_jwk(jwk)
                .map(Some)
                .map_err(|err| AuthError::Invalid(err.to_string())),
            None => Ok(None),
        }
    }
}

async fn fetch(url: &str) -> Result<JwkSet, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|err| err.to_string())?;
    client
        .get(url)
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(|err| format!("could not fetch the JWKS from {url}: {err}"))?
        .json::<JwkSet>()
        .await
        .map_err(|err| format!("invalid JWKS at {url}: {err}"))
}

/// Parses the names of `--jwt-algorithms`, such as `RS256` or `EdDSA`.
pub fn parse_algorithms(names: &[String]) -> Result<Vec<Algorithm>, String> {
    names
        .iter()
        .map(|name| {
            name.trim()
                .parse::<Algorithm>()
                .map_err(|_| format!("unknown JWT algorithm `{name}`"))
        })
        .collect()
}

/// How bearer tokens are verified.
#[derive(Debug, Default)]
pub struct JwtConfig {
    /// Verifies HS256, HS384 and HS512 tokens.
    pub secret: Option<String>,
    /// Verifies asymmetric tokens by key ID.
    pub jwks: Option<JwksSource>,
    /// The algorithms a token may use. Empty means HS256 with a secret, and every asymmetric
    /// algorithm with a JWKS.
    pub algorithms: Vec<Algorithm>,
    /// A token's `iss` must equal this when set.
    pub issuer: Option<String>,
    /// A token's `aud` must contain one of these when set. Unset, any audience is accepted.
    pub audience: Vec<String>,
}

fn is_hmac(alg: Algorithm) -> bool {
    matches!(alg, Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512)
}

impl JwtConfig {
    fn allowed(&self, alg: Algorithm) -> bool {
        if !self.algorithms.is_empty() {
            return self.algorithms.contains(&alg);
        }
        if is_hmac(alg) {
            alg == Algorithm::HS256 && self.secret.is_some()
        } else {
            self.jwks.is_some()
        }
    }

    /// Returns the verified claims, or no claims when the request is anonymous.
    pub async fn authenticate(&self, headers: &HeaderMap) -> Result<Claims, AuthError> {
        let Some(header) = headers.get(AUTHORIZATION) else {
            return Ok(Claims::new());
        };
        let value = header.to_str().map_err(|_| AuthError::Malformed)?;
        let token = value
            .strip_prefix("Bearer ")
            .ok_or(AuthError::Malformed)?
            .trim();
        if self.secret.is_none() && self.jwks.is_none() {
            return Err(AuthError::NotConfigured);
        }
        let head = jsonwebtoken::decode_header(token)
            .map_err(|err| AuthError::Invalid(err.to_string()))?;
        let alg = head.alg;
        if !self.allowed(alg) {
            return Err(AuthError::AlgorithmNotAllowed(alg));
        }

        // An HMAC token is checked only against the secret, and an asymmetric one only against the
        // JWKS, so a public key can never be used as an HMAC secret.
        let key = if is_hmac(alg) {
            let secret = self.secret.as_deref().ok_or(AuthError::NotConfigured)?;
            DecodingKey::from_secret(secret.as_bytes())
                .map_err(|err| AuthError::Invalid(err.to_string()))?
        } else {
            let jwks = self.jwks.as_ref().ok_or(AuthError::NotConfigured)?;
            jwks.key(head.kid.as_deref()).await?
        };

        // Like PostGraphile, `exp` is checked when present but not required.
        let mut validation = Validation::new(alg);
        validation.required_spec_claims.clear();
        if let Some(issuer) = &self.issuer {
            validation.set_issuer(&[issuer]);
        }
        if self.audience.is_empty() {
            validation.validate_aud = false;
        } else {
            validation.set_audience(&self.audience);
        }
        jsonwebtoken::decode::<Claims>(token, &key, &validation)
            .map(|data| data.claims)
            .map_err(|err| AuthError::Invalid(err.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use jsonwebtoken::{EncodingKey, Header, encode};
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::json;

    fn hs256(claims: serde_json::Value, secret: &str) -> String {
        encode(
            &Header::default(),
            &claims,
            &EncodingKey::from_secret(secret.as_bytes()).expect("key"),
        )
        .expect("encode")
    }

    fn headers(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    fn secret_config(secret: &str) -> JwtConfig {
        JwtConfig {
            secret: Some(secret.to_owned()),
            ..JwtConfig::default()
        }
    }

    /// An Ed25519 key pair as a JWKS, and a token signed with it.
    fn ed25519(kid: &str, claims: serde_json::Value) -> (JwkSet, String) {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).expect("keygen");
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("pair");
        let x = base64_url(pair.public_key().as_ref());
        let jwks: JwkSet = serde_json::from_value(json!({
            "keys": [{ "kty": "OKP", "crv": "Ed25519", "kid": kid, "alg": "EdDSA", "x": x }]
        }))
        .expect("jwks");
        let header = base64_url(
            json!({ "alg": "EdDSA", "typ": "JWT", "kid": kid })
                .to_string()
                .as_bytes(),
        );
        let payload = base64_url(claims.to_string().as_bytes());
        let input = format!("{header}.{payload}");
        let signature = base64_url(pair.sign(input.as_bytes()).as_ref());
        (jwks, format!("{input}.{signature}"))
    }

    /// Unpadded base64url, the encoding JWK members use.
    fn base64_url(bytes: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
            for i in 0..=chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        out
    }

    fn jwks_config(jwks: JwkSet) -> JwtConfig {
        // Each test runs in parallel, so every JWKS needs a file of its own.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("rg-jwks-{}-{n}.json", std::process::id()));
        std::fs::write(&path, serde_json::to_string(&jwks).expect("json")).expect("write");
        let source = JwksSource::from_file(path.to_str().expect("path")).expect("source");
        let _ = std::fs::remove_file(&path);
        JwtConfig {
            jwks: Some(source),
            ..JwtConfig::default()
        }
    }

    #[tokio::test]
    async fn requests_without_a_header_are_anonymous() {
        assert_eq!(
            secret_config("s")
                .authenticate(&HeaderMap::new())
                .await
                .unwrap(),
            Claims::new()
        );
    }

    #[tokio::test]
    async fn hmac_tokens_yield_their_claims() {
        let jwt = hs256(
            json!({ "role": "rustgraphile_user", "user_id": 2 }),
            "secret",
        );
        let claims = secret_config("secret")
            .authenticate(&headers(&format!("Bearer {jwt}")))
            .await
            .unwrap();
        assert_eq!(claims["role"], "rustgraphile_user");
        assert_eq!(claims["user_id"], 2);
    }

    #[tokio::test]
    async fn wrong_signatures_and_expired_tokens_are_rejected() {
        let forged = hs256(json!({ "role": "admin" }), "other");
        assert!(matches!(
            secret_config("secret")
                .authenticate(&headers(&format!("Bearer {forged}")))
                .await,
            Err(AuthError::Invalid(_))
        ));
        let expired = hs256(json!({ "exp": 1 }), "secret");
        assert!(matches!(
            secret_config("secret")
                .authenticate(&headers(&format!("Bearer {expired}")))
                .await,
            Err(AuthError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn asymmetric_tokens_are_verified_with_their_jwks_key() {
        let (jwks, token) = ed25519("key-1", json!({ "role": "rustgraphile_user", "sub": "7" }));
        let claims = jwks_config(jwks)
            .authenticate(&headers(&format!("Bearer {token}")))
            .await
            .unwrap();
        assert_eq!(claims["sub"], "7");
    }

    /// Serves `body` with `status` at `/jwks.json` on a local port, and returns its URL.
    async fn serve_jwks(status: axum::http::StatusCode, body: String) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/jwks.json", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/jwks.json",
            axum::routing::get(move || {
                let body = body.clone();
                async move { (status, body) }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        url
    }

    #[tokio::test]
    async fn a_jwks_fetched_over_http_verifies_tokens() {
        let (jwks, token) = ed25519("key-1", json!({ "role": "rustgraphile_user", "sub": "9" }));
        let url = serve_jwks(
            axum::http::StatusCode::OK,
            serde_json::to_string(&jwks).unwrap(),
        )
        .await;
        let source = JwksSource::from_url(&url).await.expect("fetched");
        let config = JwtConfig {
            jwks: Some(source),
            ..JwtConfig::default()
        };
        let claims = config
            .authenticate(&headers(&format!("Bearer {token}")))
            .await
            .unwrap();
        assert_eq!(claims["sub"], "9");
    }

    #[tokio::test]
    async fn a_jwks_url_that_does_not_answer_with_success_is_an_error() {
        let url = serve_jwks(axum::http::StatusCode::NOT_FOUND, "not found".to_owned()).await;
        let Err(err) = JwksSource::from_url(&url).await else {
            panic!("a 404 must not load a JWKS")
        };
        assert!(err.contains("could not fetch the JWKS"), "{err}");
    }

    #[tokio::test]
    async fn an_hmac_token_cannot_use_a_jwks_as_its_secret() {
        let (jwks, _) = ed25519("key-1", json!({}));
        let forged = hs256(json!({ "role": "admin" }), "public-key-bytes");
        assert_eq!(
            jwks_config(jwks)
                .authenticate(&headers(&format!("Bearer {forged}")))
                .await,
            Err(AuthError::AlgorithmNotAllowed(Algorithm::HS256))
        );
    }

    #[tokio::test]
    async fn disallowed_algorithms_and_unknown_keys_are_rejected() {
        let (jwks, token) = ed25519("key-1", json!({}));
        let mut config = jwks_config(jwks);
        config.algorithms = vec![Algorithm::RS256];
        assert_eq!(
            config
                .authenticate(&headers(&format!("Bearer {token}")))
                .await,
            Err(AuthError::AlgorithmNotAllowed(Algorithm::EdDSA))
        );

        let (other, _) = ed25519("key-2", json!({}));
        assert!(matches!(
            jwks_config(other)
                .authenticate(&headers(&format!("Bearer {token}")))
                .await,
            Err(AuthError::UnknownKey)
        ));
    }

    #[tokio::test]
    async fn an_issuer_must_match_when_configured() {
        let (jwks, token) = ed25519("key-1", json!({ "iss": "https://issuer.example" }));
        let mut config = jwks_config(jwks);
        config.issuer = Some("https://other.example".to_owned());
        assert!(matches!(
            config
                .authenticate(&headers(&format!("Bearer {token}")))
                .await,
            Err(AuthError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn the_audience_is_checked_only_when_configured() {
        let (jwks, token) = ed25519("key-1", json!({ "aud": "api://app" }));
        assert!(
            jwks_config(jwks)
                .authenticate(&headers(&format!("Bearer {token}")))
                .await
                .is_ok()
        );

        let (jwks, token) = ed25519("key-1", json!({ "aud": "api://app" }));
        let mut config = jwks_config(jwks);
        config.audience = vec!["api://other".to_owned()];
        assert!(matches!(
            config
                .authenticate(&headers(&format!("Bearer {token}")))
                .await,
            Err(AuthError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn bad_headers_and_missing_configuration_are_rejected() {
        assert_eq!(
            secret_config("s").authenticate(&headers("Basic abc")).await,
            Err(AuthError::Malformed)
        );
        let jwt = hs256(json!({ "role": "x" }), "secret");
        assert_eq!(
            JwtConfig::default()
                .authenticate(&headers(&format!("Bearer {jwt}")))
                .await,
            Err(AuthError::NotConfigured)
        );
    }

    #[test]
    fn algorithm_names_are_parsed_or_reported() {
        let names = ["RS256".to_owned(), " EdDSA ".to_owned()];
        assert_eq!(
            parse_algorithms(&names),
            Ok(vec![Algorithm::RS256, Algorithm::EdDSA])
        );
        assert_eq!(
            parse_algorithms(&["none".to_owned()]),
            Err("unknown JWT algorithm `none`".to_owned())
        );
    }

    #[test]
    fn a_missing_or_invalid_jwks_file_is_an_error() {
        let path = std::env::temp_dir().join(format!("rg-bad-jwks-{}.json", std::process::id()));
        let path = path.to_str().expect("path");
        assert!(JwksSource::from_file(path).is_err());
        std::fs::write(path, "{}").expect("write");
        let err = JwksSource::from_file(path).expect_err("no keys");
        let _ = std::fs::remove_file(path);
        assert!(err.contains("invalid JWKS"), "{err}");
    }

    #[tokio::test]
    async fn an_unknown_key_refetches_the_jwks_once_it_is_stale() {
        let (old, _) = ed25519("old", json!({}));
        let (new, token) = ed25519("new", json!({ "sub": "3" }));
        let url = serve_jwks(
            axum::http::StatusCode::OK,
            serde_json::to_string(&new).unwrap(),
        )
        .await;
        let config = |fetched: Instant| JwtConfig {
            jwks: Some(JwksSource {
                url: Some(url.clone()),
                keys: RwLock::new(old.clone()),
                fetched: RwLock::new(fetched),
            }),
            ..JwtConfig::default()
        };
        let headers = headers(&format!("Bearer {token}"));

        // Just fetched: a token with an unknown key does not trigger another fetch.
        assert_eq!(
            config(Instant::now()).authenticate(&headers).await,
            Err(AuthError::UnknownKey)
        );

        let Some(stale) = Instant::now().checked_sub(REFRESH_INTERVAL) else {
            return; // The machine booted less than a minute ago.
        };
        let claims = config(stale).authenticate(&headers).await.expect("rotated");
        assert_eq!(claims["sub"], "3");
    }
}
