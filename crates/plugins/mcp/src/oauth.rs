//! OAuth 2.1 for one person on one MCP server, done by the service.
//!
//! pi cannot do this: it lives in a container without a browser and without a public address,
//! and its sign-in is interactive. Here the service does discovery (RFC 9728 / RFC 8414),
//! registers a client (RFC 7591) or uses a Client ID Metadata Document, does PKCE S256 and
//! exchanges the code. The tokens stay in the vault; MCP calls use them, refresh them when
//! they age out, and waits for the person when there is nothing to use.

use std::time::Duration;

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::entity::server;
use crate::servers::OAuthCredentials;

const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug)]
pub struct Discovery {
    pub resource: String,
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub scopes: Option<String>,
    pub auth_methods: Vec<String>,
    pub cimd: bool,
}

#[derive(Clone, Debug)]
pub struct Client {
    pub id: String,
    pub secret: Option<String>,
    /// `none`, `client_secret_post` or `client_secret_basic`.
    pub auth_method: String,
}

#[derive(Clone, Debug)]
pub struct Flow {
    pub state: String,
    pub verifier: String,
    pub redirect_uri: String,
    pub discovery: Discovery,
    pub client: Client,
    pub scopes: Option<String>,
    pub url: String,
}

/// How the panel's page and the chat reach the service: the browser's own origin.
pub fn origin(headers: &HeaderMap) -> String {
    if let Some(origin) = headers.get("origin").and_then(|value| value.to_str().ok())
        && !origin.trim().is_empty()
    {
        return origin.trim().trim_end_matches('/').to_owned();
    }
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("http");
    let host = headers
        .get("host")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("127.0.0.1:8080");
    format!("{proto}://{host}")
}

pub fn callback_url(origin: &str) -> String {
    format!(
        "{}/api/plugins/mcp/data/oauth/callback",
        origin.trim_end_matches('/')
    )
}

pub fn client_metadata_url(origin: &str) -> String {
    format!(
        "{}/api/plugins/mcp/data/oauth/client-metadata.json",
        origin.trim_end_matches('/')
    )
}

/// The document an authorization server downloads from the `client_id` link (CIMD).
pub fn client_metadata(origin: &str) -> Value {
    json!({
        "client_id": client_metadata_url(origin),
        "client_name": "Icarus",
        "client_uri": format!("{}/", origin.trim_end_matches('/')),
        "redirect_uris": [callback_url(origin)],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none"
    })
}

fn secure(url: &str, where_: &str) -> anyhow::Result<url::Url> {
    let parsed =
        crate::client::endpoint(url, where_).map_err(|error| anyhow::anyhow!("{error}"))?;
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && is_loopback(&parsed)) {
        anyhow::bail!("{where_}: HTTPS is required (HTTP only on localhost)");
    }
    Ok(parsed)
}

fn is_loopback(url: &url::Url) -> bool {
    matches!(
        url.host_str(),
        Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
    )
}

fn http() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(TIMEOUT)
        // Discovery names its own endpoints, and a token exchange carries the grant: a redirect
        // is one more address nobody approved. The metadata URLs are tried one after another
        // instead, so a server that moves its documents still answers discovery.
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

fn auth_params(header: &str) -> Vec<(String, String)> {
    let source = header
        .trim()
        .strip_prefix("Bearer ")
        .or_else(|| header.trim().strip_prefix("bearer "))
        .unwrap_or(header.trim());
    let mut out = Vec::new();
    let bytes = source.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        while index < bytes.len() && (bytes[index].is_ascii_whitespace() || bytes[index] == b',') {
            index += 1;
        }
        let start = index;
        while index < bytes.len()
            && (bytes[index].is_ascii_alphanumeric()
                || bytes[index] == b'_'
                || bytes[index] == b'-')
        {
            index += 1;
        }
        let name = source[start..index].to_ascii_lowercase();
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() || bytes[index] != b'=' {
            continue;
        }
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let value = if index < bytes.len() && bytes[index] == b'"' {
            index += 1;
            let start = index;
            while index < bytes.len() && bytes[index] != b'"' {
                index += 1;
            }
            let value = source[start..index].to_owned();
            index += 1;
            value
        } else {
            let start = index;
            while index < bytes.len() && bytes[index] != b',' && !bytes[index].is_ascii_whitespace()
            {
                index += 1;
            }
            source[start..index].to_owned()
        };
        if !name.is_empty() {
            out.push((name, value));
        }
    }
    out
}

async fn get_json(url: &str) -> anyhow::Result<Option<Value>> {
    let response = http()?
        .get(url)
        .header(ACCEPT, "application/json")
        .send()
        .await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND
        || response.status() == reqwest::StatusCode::GONE
    {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Ok(None);
    }
    let text = response.text().await?;
    if text.trim().is_empty() {
        return Ok(Some(Value::Object(Default::default())));
    }
    Ok(serde_json::from_str(&text).ok())
}

/// The first step MCP prescribes: the server's 401 says where its token lives.
async fn challenge(
    row: &server::Model,
    token: Option<&str>,
) -> anyhow::Result<(Option<String>, Option<String>)> {
    let client = http()?;
    let url = crate::client::endpoint(&row.url, "MCP server URL")
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let mut request = client
        .post(url)
        .header(ACCEPT, "application/json, text/event-stream")
        .header(CONTENT_TYPE, "application/json")
        .body(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "icarus", "version": "0.1.0" }
                }
            })
            .to_string(),
        );
    for (name, value) in crate::client::headers(row, token) {
        if let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            request = request.header(name, value);
        }
    }
    let response = request.send().await?;
    let status = response.status();
    let header = response
        .headers()
        .get("www-authenticate")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let params = auth_params(&header);
    let find = |name: &str| {
        params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Ok((find("resource_metadata"), find("scope")));
    }
    Ok((None, None))
}

fn resource_metadata_urls(server_url: &url::Url) -> Vec<String> {
    let origin = server_url.origin().ascii_serialization();
    let path = server_url.path().trim_end_matches('/');
    if path.is_empty() {
        vec![format!("{origin}/.well-known/oauth-protected-resource")]
    } else {
        vec![
            format!("{origin}/.well-known/oauth-protected-resource{path}"),
            format!("{origin}/.well-known/oauth-protected-resource"),
        ]
    }
}

fn issuer_metadata_urls(issuer: &url::Url) -> Vec<String> {
    let origin = issuer.origin().ascii_serialization();
    let path = issuer.path().trim_end_matches('/');
    if path.is_empty() {
        vec![
            format!("{origin}/.well-known/oauth-authorization-server"),
            format!("{origin}/.well-known/openid-configuration"),
        ]
    } else {
        vec![
            format!("{origin}/.well-known/oauth-authorization-server{path}"),
            format!("{origin}/.well-known/openid-configuration{path}"),
            format!("{origin}{path}/.well-known/openid-configuration"),
        ]
    }
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    value[key]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn text(value: &Value, key: &str) -> Option<String> {
    value[key]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// RFC 9728 resource metadata, then RFC 8414 authorization server metadata.
pub async fn discover(
    row: &server::Model,
    token: Option<&str>,
    stored: Option<&OAuthCredentials>,
) -> anyhow::Result<Discovery> {
    let server_url = secure(&row.url, "MCP server URL")?;
    // A previous grant already knows where everything is; reusing it keeps a repeat sign-in
    // working when discovery is temporarily down.
    if let Some(stored) = stored
        && !stored.token_endpoint.is_empty()
        && !stored.authorization_endpoint.is_empty()
        && let (Ok(token_endpoint), Ok(authorization_endpoint)) = (
            secure(&stored.token_endpoint, "token endpoint"),
            secure(&stored.authorization_endpoint, "authorization endpoint"),
        )
    {
        return Ok(Discovery {
            resource: stored.resource.clone(),
            issuer: stored.issuer.clone(),
            authorization_endpoint: authorization_endpoint.to_string(),
            token_endpoint: token_endpoint.to_string(),
            registration_endpoint: stored
                .registration_endpoint
                .as_deref()
                .and_then(|url| secure(url, "registration endpoint").ok())
                .map(|url| url.to_string()),
            scopes: stored.scope.clone(),
            auth_methods: vec![
                "none".to_owned(),
                "client_secret_post".to_owned(),
                "client_secret_basic".to_owned(),
            ],
            cimd: false,
        });
    }
    let (challenge_metadata, challenge_scope) = challenge(row, token).await?;
    let mut resource: Option<Value> = None;
    if let Some(metadata) = &challenge_metadata
        && let Ok(url) = secure(metadata, "resource_metadata")
        && let Some(body) = get_json(url.as_str()).await?
        && body.is_object()
    {
        resource = Some(body);
    }
    if resource.is_none() {
        for candidate in resource_metadata_urls(&server_url) {
            if let Some(body) = get_json(&candidate).await?
                && body.is_object()
            {
                resource = Some(body);
                break;
            }
        }
    }
    let resource = resource.ok_or_else(|| {
        anyhow::anyhow!("the MCP server did not say where its token lives (no RFC 9728 metadata)")
    })?;
    let auth_servers = strings(&resource, "authorization_servers");
    let issuer_raw = auth_servers
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("the server metadata has no authorization_servers"))?;
    let issuer_url = secure(&issuer_raw, "authorization server")?;
    let issuer = issuer_url.as_str().trim_end_matches('/').to_owned();
    let mut metadata: Option<Value> = None;
    for candidate in issuer_metadata_urls(&issuer_url) {
        if let Some(body) = get_json(&candidate).await?
            && body.is_object()
        {
            metadata = Some(body);
            break;
        }
    }
    let metadata = metadata.ok_or_else(|| {
        anyhow::anyhow!("the authorization server {issuer} did not publish its metadata")
    })?;
    let authorization_endpoint = text(&metadata, "authorization_endpoint").ok_or_else(|| {
        anyhow::anyhow!("the authorization server metadata has no authorization_endpoint")
    })?;
    let token_endpoint = text(&metadata, "token_endpoint").ok_or_else(|| {
        anyhow::anyhow!("the authorization server metadata has no token_endpoint")
    })?;
    let methods = strings(&metadata, "code_challenge_methods_supported");
    if !methods.is_empty() && !methods.iter().any(|method| method == "S256") {
        anyhow::bail!("the authorization server does not support PKCE S256");
    }
    let scopes = text(&resource, "scopes_supported")
        .or_else(|| {
            let scopes = strings(&resource, "scopes_supported");
            (!scopes.is_empty()).then(|| scopes.join(" "))
        })
        .or_else(|| challenge_scope.clone())
        .or_else(|| {
            let scopes = strings(&metadata, "scopes_supported");
            (!scopes.is_empty()).then(|| scopes.join(" "))
        });
    let resource_url = text(&resource, "resource")
        .and_then(|value| secure(&value, "resource").ok())
        .unwrap_or(server_url);
    Ok(Discovery {
        resource: canonical_resource(&resource_url),
        issuer,
        authorization_endpoint: secure(&authorization_endpoint, "authorization endpoint")?
            .to_string(),
        token_endpoint: secure(&token_endpoint, "token endpoint")?.to_string(),
        registration_endpoint: text(&metadata, "registration_endpoint")
            .and_then(|value| secure(&value, "registration endpoint").ok())
            .map(|url| url.to_string()),
        scopes,
        auth_methods: strings(&metadata, "token_endpoint_auth_methods_supported"),
        cimd: metadata["client_id_metadata_document_supported"].as_bool() == Some(true),
    })
}

/// RFC 8707: no fragment, no trailing slash on a path.
pub fn canonical_resource(url: &url::Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/').to_owned();
    format!("{}{}", url.origin().ascii_serialization(), path)
}

fn random_token() -> String {
    // Two v4 UUIDs: 244 random bits, and only PKCE's unreserved characters.
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

async fn register(
    discovery: &Discovery,
    redirect_uri: &str,
    scopes: Option<&str>,
) -> anyhow::Result<Client> {
    let endpoint = discovery
        .registration_endpoint
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("the server cannot register an OAuth client"))?;
    let method = if discovery.auth_methods.is_empty()
        || discovery.auth_methods.iter().any(|method| method == "none")
    {
        "none"
    } else if discovery
        .auth_methods
        .iter()
        .any(|method| method == "client_secret_post")
    {
        "client_secret_post"
    } else {
        "client_secret_basic"
    };
    let mut payload = json!({
        "client_name": "Icarus",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": method
    });
    if let Some(scopes) = scopes {
        payload["scope"] = Value::String(scopes.to_owned());
    }
    let response = http()?
        .post(endpoint)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .body(payload.to_string())
        .send()
        .await?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        anyhow::bail!(
            "the OAuth client registration failed: {}",
            text(&body, "error_description")
                .or_else(|| text(&body, "error"))
                .unwrap_or_else(|| format!("HTTP {status}"))
        );
    }
    let id = text(&body, "client_id").ok_or_else(|| {
        anyhow::anyhow!("the server registered a client but returned no client_id")
    })?;
    let secret = text(&body, "client_secret");
    let returned = text(&body, "token_endpoint_auth_method").unwrap_or_else(|| method.to_owned());
    let auth_method = if secret.is_some() && returned == "none" {
        "client_secret_post".to_owned()
    } else if secret.is_some() {
        returned
    } else {
        "none".to_owned()
    };
    Ok(Client {
        id,
        secret,
        auth_method,
    })
}

/// Starts the flow: discovery, a client, PKCE, and the address the browser must visit.
pub async fn start(
    row: &server::Model,
    origin: &str,
    stored: Option<&OAuthCredentials>,
) -> anyhow::Result<Flow> {
    let discovery = discover(row, None, stored).await?;
    let redirect_uri = callback_url(origin);
    let scopes = stored
        .and_then(|stored| stored.scope.clone())
        .or_else(|| discovery.scopes.clone());
    let client = if let Some(stored) = stored
        && stored.redirect_uri == redirect_uri
        && !stored.client_id.is_empty()
    {
        Client {
            id: stored.client_id.clone(),
            secret: stored.client_secret.clone(),
            auth_method: stored.token_endpoint_auth_method.clone(),
        }
    } else if discovery.registration_endpoint.is_some() {
        register(&discovery, &redirect_uri, scopes.as_deref()).await?
    } else if discovery.cimd && origin.starts_with("https://") {
        Client {
            id: client_metadata_url(origin),
            secret: None,
            auth_method: "none".to_owned(),
        }
    } else {
        anyhow::bail!(
            "the server cannot register an OAuth client (no registration endpoint and no CIMD)"
        );
    };
    let verifier = random_token();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_token();
    let mut url = url::Url::parse(&discovery.authorization_endpoint)?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("response_type", "code");
        query.append_pair("client_id", &client.id);
        query.append_pair("redirect_uri", &redirect_uri);
        if let Some(scopes) = &scopes {
            query.append_pair("scope", scopes);
        }
        query.append_pair("state", &state);
        query.append_pair("code_challenge", &challenge);
        query.append_pair("code_challenge_method", "S256");
        // RFC 8707: the token is issued for this exact resource. MCP asks for it always.
        query.append_pair("resource", &discovery.resource);
    }
    Ok(Flow {
        state,
        verifier,
        redirect_uri,
        discovery,
        client,
        scopes,
        url: url.to_string(),
    })
}

async fn token_request(
    endpoint: &str,
    body: &[(String, String)],
    client: &Client,
) -> anyhow::Result<Value> {
    let endpoint = secure(endpoint, "token endpoint")?;
    let mut form = body.to_vec();
    form.push(("client_id".to_owned(), client.id.clone()));
    let mut request = http()?
        .post(endpoint)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(ACCEPT, "application/json");
    if client.auth_method == "client_secret_basic"
        && let Some(secret) = &client.secret
    {
        let raw = format!("{}:{}", client.id, secret);
        request = request.header(
            reqwest::header::AUTHORIZATION,
            format!("Basic {}", STANDARD.encode(raw)),
        );
    }
    if client.auth_method == "client_secret_post"
        && let Some(secret) = &client.secret
    {
        form.push(("client_secret".to_owned(), secret.clone()));
    }
    let response = request.form(&form).send().await?;
    let status = response.status();
    let raw = response.text().await?;
    let body: Value = serde_json::from_str(&raw)
        .or_else(|_| {
            serde_urlencoded::from_str::<Value>(&raw)
                .map_err(|error| serde_json::Error::io(std::io::Error::other(error)))
        })
        .unwrap_or(Value::Null);
    if !status.is_success() {
        anyhow::bail!(
            "the authorization server refused the token: {}",
            text(&body, "error_description")
                .or_else(|| text(&body, "error"))
                .unwrap_or_else(|| raw.chars().take(200).collect())
        );
    }
    if text(&body, "access_token").is_none() {
        anyhow::bail!("the authorization server returned no access_token");
    }
    Ok(body)
}

fn expires_at(body: &Value) -> Option<i64> {
    let seconds = body["expires_in"]
        .as_i64()
        .or_else(|| body["expires_in"].as_f64().map(|value| value as i64))?;
    (seconds > 0).then(|| chrono::Utc::now().timestamp_millis() + seconds * 1000)
}

/// Exchanges the code and returns what the vault keeps.
pub async fn complete(flow: &Flow, code: &str) -> anyhow::Result<OAuthCredentials> {
    let body = token_request(
        &flow.discovery.token_endpoint,
        &[
            ("grant_type".to_owned(), "authorization_code".to_owned()),
            ("code".to_owned(), code.to_owned()),
            ("redirect_uri".to_owned(), flow.redirect_uri.clone()),
            ("code_verifier".to_owned(), flow.verifier.clone()),
            ("resource".to_owned(), flow.discovery.resource.clone()),
        ],
        &flow.client,
    )
    .await?;
    Ok(credentials(flow, &body, None))
}

fn credentials(flow: &Flow, body: &Value, previous: Option<&OAuthCredentials>) -> OAuthCredentials {
    OAuthCredentials {
        access_token: text(body, "access_token").unwrap_or_default(),
        refresh_token: text(body, "refresh_token")
            .or_else(|| previous.and_then(|previous| previous.refresh_token.clone())),
        token_type: text(body, "token_type"),
        scope: text(body, "scope")
            .or_else(|| flow.scopes.clone())
            .or_else(|| previous.and_then(|previous| previous.scope.clone())),
        expires_at: expires_at(body),
        authorization_endpoint: flow.discovery.authorization_endpoint.clone(),
        token_endpoint: flow.discovery.token_endpoint.clone(),
        registration_endpoint: flow.discovery.registration_endpoint.clone(),
        issuer: flow.discovery.issuer.clone(),
        resource: flow.discovery.resource.clone(),
        client_id: flow.client.id.clone(),
        client_secret: flow.client.secret.clone(),
        token_endpoint_auth_method: flow.client.auth_method.clone(),
        redirect_uri: flow.redirect_uri.clone(),
        authorized_at: chrono::Utc::now().timestamp_millis(),
    }
}

/// A new access token from the stored refresh token.
pub async fn refresh(credentials_in: &OAuthCredentials) -> anyhow::Result<OAuthCredentials> {
    let Some(refresh_token) = credentials_in.refresh_token.clone() else {
        anyhow::bail!("there is no refresh_token: the person has to sign in again");
    };
    let token_endpoint = secure(&credentials_in.token_endpoint, "token endpoint")?;
    let client = Client {
        id: credentials_in.client_id.clone(),
        secret: credentials_in.client_secret.clone(),
        auth_method: credentials_in.token_endpoint_auth_method.clone(),
    };
    let body = token_request(
        token_endpoint.as_str(),
        &[
            ("grant_type".to_owned(), "refresh_token".to_owned()),
            ("refresh_token".to_owned(), refresh_token),
            ("resource".to_owned(), credentials_in.resource.clone()),
        ],
        &client,
    )
    .await?;
    let discovery = Discovery {
        resource: credentials_in.resource.clone(),
        issuer: credentials_in.issuer.clone(),
        authorization_endpoint: credentials_in.authorization_endpoint.clone(),
        token_endpoint: token_endpoint.to_string(),
        registration_endpoint: credentials_in.registration_endpoint.clone(),
        scopes: credentials_in.scope.clone(),
        auth_methods: Vec::new(),
        cimd: false,
    };
    let flow = Flow {
        state: String::new(),
        verifier: String::new(),
        redirect_uri: credentials_in.redirect_uri.clone(),
        discovery,
        client,
        scopes: credentials_in.scope.clone(),
        url: String::new(),
    };
    Ok(credentials(&flow, &body, Some(credentials_in)))
}

#[cfg(test)]
mod tests {
    use super::secure;

    #[test]
    fn oauth_endpoints_are_https_or_loopback() {
        assert!(secure("https://auth.example/token", "token endpoint").is_ok());
        assert!(secure("http://127.0.0.1:9000/token", "token endpoint").is_ok());
        assert!(secure("http://localhost:9000/token", "token endpoint").is_ok());
        assert!(secure("http://[::1]:9000/token", "token endpoint").is_ok());
        assert!(secure("http://auth.example/token", "token endpoint").is_err());
        assert!(secure("http://192.168.1.10/token", "token endpoint").is_err());
        assert!(secure("http://169.254.169.254/latest", "token endpoint").is_err());
        assert!(secure("https://user:pass@auth.example/token", "token endpoint").is_err());
        assert!(secure("https://auth.example/token#frag", "token endpoint").is_err());
    }
}
