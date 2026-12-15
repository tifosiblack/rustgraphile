//! OpenID Connect login for the GraphiQL page. The server reads the issuer's discovery document,
//! and the page runs the authorization code flow with PKCE against the endpoints it reports. The
//! tokens it gets are verified like any other bearer token, against the discovered JWKS.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The public part of the login, served to the GraphiQL page at `/auth-config`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OidcPublic {
    pub client_id: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub scope: String,
    /// `access_token` or `id_token`: the token the page sends as a bearer token.
    pub token: String,
}

/// What the server needs to know to start a login.
#[derive(Debug, Clone)]
pub struct OidcSettings {
    pub issuer: String,
    pub client_id: String,
    pub scope: String,
    pub token: String,
}

/// A discovered issuer: the endpoints the page uses, and the JWKS the server verifies tokens with.
#[derive(Debug, Clone)]
pub struct Discovered {
    pub public: OidcPublic,
    pub issuer: String,
    pub jwks_uri: String,
}

#[derive(Deserialize)]
struct Document {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
}

/// Reads `<issuer>/.well-known/openid-configuration`. The document's `issuer` must equal the
/// configured one, as OpenID Connect requires.
pub async fn discover(settings: &OidcSettings) -> Result<Discovered, String> {
    if !matches!(settings.token.as_str(), "access_token" | "id_token") {
        return Err(format!(
            "--oidc-token must be `access` or `id`, got `{}`",
            settings.token
        ));
    }
    let url = format!(
        "{}/.well-known/openid-configuration",
        settings.issuer.trim_end_matches('/')
    );
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|err| err.to_string())?;
    let document: Document = client
        .get(&url)
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(|err| format!("could not read {url}: {err}"))?
        .json()
        .await
        .map_err(|err| format!("invalid discovery document at {url}: {err}"))?;
    if document.issuer != settings.issuer {
        return Err(format!(
            "discovery document at {url} names issuer `{}`, but --oidc-issuer is `{}`",
            document.issuer, settings.issuer
        ));
    }
    Ok(Discovered {
        public: OidcPublic {
            client_id: settings.client_id.clone(),
            authorization_endpoint: document.authorization_endpoint,
            token_endpoint: document.token_endpoint,
            scope: settings.scope.clone(),
            token: settings.token.clone(),
        },
        issuer: document.issuer,
        jwks_uri: document.jwks_uri,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Json;
    use axum::Router;
    use axum::routing::get;
    use serde_json::json;

    fn settings(issuer: &str) -> OidcSettings {
        OidcSettings {
            issuer: issuer.to_owned(),
            client_id: "graphiql".to_owned(),
            scope: "openid profile".to_owned(),
            token: "access_token".to_owned(),
        }
    }

    #[tokio::test]
    async fn discovery_reads_the_endpoints_of_a_matching_issuer() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let document = json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/authorize"),
            "token_endpoint": format!("{base}/token"),
            "jwks_uri": format!("{base}/jwks"),
        });
        let app = Router::new().route(
            "/.well-known/openid-configuration",
            get(move || {
                let document = document.clone();
                async move { Json(document) }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let found = discover(&settings(&base)).await.expect("discovered");
        assert_eq!(
            found.public.authorization_endpoint,
            format!("{base}/authorize")
        );
        assert_eq!(found.public.token_endpoint, format!("{base}/token"));
        assert_eq!(found.jwks_uri, format!("{base}/jwks"));
        assert_eq!(found.public.client_id, "graphiql");
    }

    #[tokio::test]
    async fn a_document_for_another_issuer_is_rejected() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/.well-known/openid-configuration",
            get(move || async move {
                Json(json!({
                    "issuer": "https://someone-else.example",
                    "authorization_endpoint": "https://someone-else.example/authorize",
                    "token_endpoint": "https://someone-else.example/token",
                    "jwks_uri": "https://someone-else.example/jwks",
                }))
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let err = discover(&settings(&base)).await.unwrap_err();
        assert!(err.contains("someone-else.example"), "{err}");
    }
}
