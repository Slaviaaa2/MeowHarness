//! Sign in with ChatGPT using the documented open-source OAuth flow.
//! A state-validated callback must be exchanged and its ID token verified before
//! the resulting credentials can be used for plan inference.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use meh_core::{MehError, Result};
use reqwest::Url;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const AUTHORIZE: &str = "https://auth.openai.com/api/accounts/authorize";
const RESOURCE: &str = "https://api.openai.com/v1";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const DYNAMIC_CLIENT: &str = "dynamic_agent_client";

fn random_secret() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| MehError::Config("cannot obtain secure randomness".into()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Get or initialize this installation's stable opaque host identifier.
/// The caller supplies a private application directory shared by all local processes.
pub fn load_or_create_host_id(
    store: &dyn meh_config::credentials::CredentialStore,
    private_dir: &std::path::Path,
) -> Result<String> {
    std::fs::create_dir_all(private_dir)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(private_dir.join("chatgpt-host.lock"))?;
    lock.lock()?;
    const KEY: &str = "chatgpt:host-id";
    if let Some(host) = store.get_secret(KEY)? {
        let id = host
            .strip_prefix("urn:uuid:")
            .and_then(|s| uuid::Uuid::parse_str(s).ok());
        if id.is_none() {
            return Err(MehError::Config("stored ChatGPT host ID is invalid".into()));
        }
        return Ok(host);
    }
    let host = format!("urn:uuid:{}", uuid::Uuid::new_v4());
    store.set_secret(KEY, &host)?;
    Ok(host)
}

/// A loopback-only OAuth callback listener; bind before showing the authorization URL.
pub struct LoopbackListener {
    listener: std::net::TcpListener,
    login_url: String,
    redirect_uri: String,
}
impl LoopbackListener {
    pub fn bind() -> Result<Self> {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let login_url = format!("http://127.0.0.1:{port}/login");
        let redirect_uri = format!("http://127.0.0.1:{port}/auth/callback");
        Ok(Self {
            listener,
            login_url,
            redirect_uri,
        })
    }
    /// Short local URL (`http://127.0.0.1:<port>/login`) that redirects the browser to the full
    /// OpenAI OAuth authorization URL without line-wrapping or corrupting `redirect_uri`.
    pub fn login_url(&self) -> &str {
        &self.login_url
    }
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }
    /// Wait for a single callback. Serves a 302 redirect on `/login` (and `/`) and ignores
    /// benign browser requests like `/favicon.ico` while waiting for `/auth/callback?...`.
    pub fn receive(
        self,
        attempt: AuthorizationAttempt,
        timeout: std::time::Duration,
    ) -> Result<ValidatedCallback> {
        use std::io::{BufRead, Read, Write};
        let deadline = std::time::Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| MehError::Config("invalid callback timeout".into()))?;
        let port = self.listener.local_addr()?.port();
        loop {
            match self.listener.accept() {
                Ok((mut socket, peer)) => {
                    if !peer.ip().is_loopback() {
                        continue;
                    }
                    socket.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
                    let mut line = String::new();
                    let mut reader = std::io::BufReader::new((&socket).take(8192));
                    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                        // Browsers often open speculative preconnect sockets and close them.
                        continue;
                    }
                    let mut parts = line.split_whitespace();
                    let method = parts.next();
                    let target = parts.next();
                    let version = parts.next();
                    let http_ok = version.is_some_and(|v| v == "HTTP/1.1" || v == "HTTP/1.0")
                        && parts.next().is_none();
                    if http_ok && method == Some("GET") {
                        match target {
                            Some("/login") | Some("/") => {
                                let location = attempt.authorization_url().as_str();
                                let _ = write!(
                                    socket,
                                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nCache-Control: no-store\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                );
                                continue;
                            }
                            Some("/favicon.ico") | Some("/robots.txt") => {
                                let _ = write!(
                                    socket,
                                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                );
                                continue;
                            }
                            _ => {}
                        }
                    } else if http_ok && method == Some("HEAD") {
                        let _ = write!(
                            socket,
                            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                        continue;
                    }
                    let valid = method == Some("GET") && http_ok;
                    let result = if valid {
                        match target {
                            Some(target) if target.starts_with("/auth/callback?") => attempt
                                .validate_callback(&format!("http://127.0.0.1:{port}{target}")),
                            _ => Err(MehError::Config("invalid OAuth callback path".into())),
                        }
                    } else {
                        Err(MehError::Config("invalid OAuth callback request".into()))
                    };
                    let message = if result.is_ok() {
                        "Sign-in received. You can close this window."
                    } else {
                        "Sign-in failed. Return to the application."
                    };
                    let _ = write!(
                        socket,
                        "HTTP/1.1 {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        if result.is_ok() { "200 OK" } else { "400 Bad Request" },
                        message.len(),
                        message
                    );
                    return result;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        return Err(MehError::Config("OAuth callback timed out".into()));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

/// One-time authorization transaction. Do not log or persist this value.
pub struct AuthorizationAttempt {
    state: String,
    nonce: String,
    verifier: String,
    redirect: Url,
    issued_client: Option<String>,
    url: Url,
}
/// State-validated callback, not a verified identity or authorization grant.
pub struct ValidatedCallback {
    code: String,
    client_id: String,
    code_verifier: String,
    nonce: String,
    redirect_uri: String,
}
impl AuthorizationAttempt {
    /// Creates a fresh PKCE transaction; the caller must start the listener first.
    pub fn new(redirect: &str, host_id: &str, issued_client: Option<&str>) -> Result<Self> {
        let redirect = Url::parse(redirect)
            .map_err(|_| MehError::Config("invalid OAuth redirect URI".into()))?;
        if redirect.scheme() != "http"
            || redirect.host_str() != Some("127.0.0.1")
            || redirect.port().is_none()
            || redirect.path() != "/auth/callback"
            || redirect.query().is_some()
            || redirect.fragment().is_some()
            || !redirect.username().is_empty()
            || redirect.password().is_some()
        {
            return Err(MehError::Config(
                "OAuth redirect must be http://127.0.0.1:<port>/auth/callback".into(),
            ));
        }
        if host_id.is_empty() || issued_client.is_some_and(|v| v.is_empty() || v == DYNAMIC_CLIENT)
        {
            return Err(MehError::Config("invalid host or issued client ID".into()));
        }
        let state = random_secret()?;
        let nonce = random_secret()?;
        let verifier = random_secret()?;
        let mut url = Url::parse(AUTHORIZE).expect("static URL");
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("client_id", issued_client.unwrap_or(DYNAMIC_CLIENT));
            if issued_client.is_none() {
                q.append_pair("agent_name_hint", "Meow Harness");
            }
            q.append_pair("ext_agent_host_id", host_id)
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", redirect.as_str())
                .append_pair("scope", SCOPES)
                .append_pair("resource", RESOURCE)
                .append_pair("state", &state)
                .append_pair("nonce", &nonce)
                .append_pair("code_challenge_method", "S256")
                .append_pair("code_challenge", &challenge(&verifier));
        }
        Ok(Self {
            state,
            nonce,
            verifier,
            redirect,
            issued_client: issued_client.map(str::to_owned),
            url,
        })
    }
    pub fn authorization_url(&self) -> &Url {
        &self.url
    }
    /// Consumes the pending transaction to prevent accidental callback reuse.
    pub fn validate_callback(self, callback: &str) -> Result<ValidatedCallback> {
        let url =
            Url::parse(callback).map_err(|_| MehError::Config("invalid OAuth callback".into()))?;
        if url.scheme() != self.redirect.scheme()
            || url.host_str() != self.redirect.host_str()
            || url.port_or_known_default() != self.redirect.port_or_known_default()
            || url.path() != self.redirect.path()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(MehError::Config("OAuth callback URI mismatch".into()));
        }
        let mut params = HashMap::new();
        for (key, value) in url.query_pairs() {
            if params
                .insert(key.into_owned(), value.into_owned())
                .is_some()
            {
                return Err(MehError::Config(
                    "duplicate OAuth callback parameter".into(),
                ));
            }
        }
        if params.get("state") != Some(&self.state) {
            return Err(MehError::Config("OAuth state mismatch".into()));
        }
        if params.contains_key("error") {
            return Err(MehError::Config(
                "OAuth authorization was declined or failed".into(),
            ));
        }
        let code = params
            .remove("code")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| MehError::Config("OAuth callback missing code".into()))?;
        let supplied = params.remove("client_id");
        let client_id = match (self.issued_client, supplied) {
            (Some(expected), Some(actual)) if expected != actual => {
                return Err(MehError::Config("OAuth client ID mismatch".into()))
            }
            (Some(expected), _) => expected,
            (None, Some(actual)) if !actual.is_empty() && actual != DYNAMIC_CLIENT => actual,
            (None, _) => {
                return Err(MehError::Config(
                    "OAuth callback missing issued client ID".into(),
                ))
            }
        };
        Ok(ValidatedCallback {
            code,
            client_id,
            code_verifier: self.verifier,
            nonce: self.nonce,
            redirect_uri: self.redirect.into(),
        })
    }
}

const TOKEN_ENDPOINT: &str = "https://auth.openai.com/api/accounts/oauth/token";
const JWKS_ENDPOINT: &str = "https://auth.openai.com/.well-known/jwks.json";
const ISSUER: &str = "https://auth.openai.com";

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    id_token: String,
    token_type: String,
    expires_in: u64,
    scope: String,
}
#[derive(serde::Deserialize)]
struct IdentityClaims {
    sub: String,
    nonce: String,
    aud: serde_json::Value,
    azp: Option<String>,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredCredentials {
    client_id: String,
    issuer: String,
    subject: String,
    saved_at_unix: u64,
    tokens: TokenResponse,
}
/// Non-secret metadata about the verified account. Tokens stay in CredentialStore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedAccount {
    pub client_id: String,
    pub subject: String,
    pub plan_usage_enabled: bool,
}

fn verify_identity(
    id_token: &str,
    jwks: &serde_json::Value,
    client_id: &str,
    nonce: &str,
) -> Result<String> {
    use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
    let invalid = || MehError::Config("ChatGPT identity token validation failed".into());
    let header = decode_header(id_token).map_err(|_| invalid())?;
    if header.alg != Algorithm::RS256 {
        return Err(invalid());
    }
    let kid = header.kid.as_deref().ok_or_else(invalid)?;
    let keys = jwks["keys"].as_array().ok_or_else(invalid)?;
    let mut matches = keys.iter().filter(|key| key["kid"].as_str() == Some(kid));
    let key = matches.next().ok_or_else(invalid)?;
    if matches.next().is_some()
        || key["kty"] != "RSA"
        || key["alg"] != "RS256"
        || key["use"] != "sig"
    {
        return Err(invalid());
    }
    let key: jsonwebtoken::jwk::Jwk = serde_json::from_value(key.clone()).map_err(|_| invalid())?;
    let key = DecodingKey::from_jwk(&key).map_err(|_| invalid())?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&[ISSUER]);
    validation.set_audience(&[client_id]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.leeway = 0;
    let claims = decode::<IdentityClaims>(id_token, &key, &validation)
        .map_err(|_| invalid())?
        .claims;
    if claims.sub.is_empty() || claims.nonce != nonce {
        return Err(invalid());
    }
    if claims.aud.as_array().is_some_and(|a| a.len() > 1)
        && claims.azp.as_deref() != Some(client_id)
    {
        return Err(invalid());
    }
    if claims.azp.as_deref().is_some_and(|azp| azp != client_id) {
        return Err(invalid());
    }
    Ok(claims.sub)
}

impl ValidatedCallback {
    /// Exchange the code, validate OpenAI's signed ID token, and save the complete
    /// token set as one credential-store value. For an existing account pass its
    /// verified subject to prevent replacing it with a different account.
    pub fn exchange_and_store(
        self,
        store: &dyn meh_config::credentials::CredentialStore,
        credential_id: &str,
        expected_subject: Option<&str>,
    ) -> Result<ConnectedAccount> {
        let client = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|_| MehError::Config("cannot initialize OAuth client".into()))?;
        self.exchange_and_store_using(
            &client,
            TOKEN_ENDPOINT,
            JWKS_ENDPOINT,
            store,
            credential_id,
            expected_subject,
        )
    }
    fn exchange_and_store_using(
        self,
        client: &reqwest::blocking::Client,
        token_endpoint: &str,
        jwks_endpoint: &str,
        store: &dyn meh_config::credentials::CredentialStore,
        credential_id: &str,
        expected_subject: Option<&str>,
    ) -> Result<ConnectedAccount> {
        let error = || MehError::Credential {
            provider: credential_id.into(),
            message: "ChatGPT sign-in failed".into(),
        };
        if credential_id.is_empty() {
            return Err(MehError::Config("credential ID must not be empty".into()));
        }
        let response = client
            .post(token_endpoint)
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", self.client_id.as_str()),
                ("code", self.code.as_str()),
                ("code_verifier", self.code_verifier.as_str()),
                ("redirect_uri", self.redirect_uri.as_str()),
                ("resource", RESOURCE),
            ])
            .send()
            .map_err(|_| error())?;
        if !response.status().is_success() {
            return Err(error());
        }
        let tokens: TokenResponse = response.json().map_err(|_| error())?;
        if tokens.access_token.is_empty()
            || tokens.id_token.is_empty()
            || !tokens.token_type.eq_ignore_ascii_case("bearer")
            || tokens.expires_in == 0
        {
            return Err(error());
        }
        let response = client.get(jwks_endpoint).send().map_err(|_| error())?;
        if !response.status().is_success() {
            return Err(error());
        }
        let jwks: serde_json::Value = response.json().map_err(|_| error())?;
        let subject = verify_identity(&tokens.id_token, &jwks, &self.client_id, &self.nonce)?;
        if expected_subject.is_some_and(|expected| expected != subject) {
            return Err(error());
        }
        // Never silently replace a stored registration with another account or client.
        if let Some(existing) = store.get_secret(credential_id)? {
            let record: serde_json::Value = serde_json::from_str(&existing).map_err(|_| error())?;
            if record["issuer"] != ISSUER
                || record["subject"] != subject
                || record["client_id"] != self.client_id
            {
                return Err(error());
            }
        }
        let saved_at_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| error())?
            .as_secs();
        let value = serde_json::to_string(&StoredCredentials {
            client_id: self.client_id.clone(),
            issuer: ISSUER.into(),
            subject: subject.clone(),
            saved_at_unix,
            tokens: tokens.clone(),
        })
        .map_err(|_| error())?;
        store.set_secret(credential_id, &value)?;
        Ok(ConnectedAccount {
            client_id: self.client_id,
            subject,
            plan_usage_enabled: plan_permission_granted(&tokens.scope),
        })
    }
}

#[derive(serde::Deserialize)]
struct RefreshResponse {
    access_token: String,
    refresh_token: String,
    token_type: String,
    expires_in: u64,
    scope: Option<String>,
}
/// Renew a near-expiry access token. All local processes must use the same lock directory.
/// A refresh token rotates: the replacement is saved as a single credential-store value.
pub fn refresh_stored_credentials(
    store: &dyn meh_config::credentials::CredentialStore,
    private_dir: &std::path::Path,
    credential_id: &str,
) -> Result<()> {
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|_| MehError::Config("cannot initialize OAuth client".into()))?;
    refresh_using(store, private_dir, credential_id, &client, TOKEN_ENDPOINT)
}
fn refresh_using(
    store: &dyn meh_config::credentials::CredentialStore,
    private_dir: &std::path::Path,
    credential_id: &str,
    client: &reqwest::blocking::Client,
    token_endpoint: &str,
) -> Result<()> {
    let error = || MehError::Credential {
        provider: credential_id.into(),
        message: "ChatGPT token refresh failed".into(),
    };
    if credential_id.is_empty() {
        return Err(error());
    }
    std::fs::create_dir_all(private_dir)?;
    let lock_name = format!(
        "chatgpt-refresh-{}.lock",
        URL_SAFE_NO_PAD.encode(Sha256::digest(credential_id.as_bytes()))
    );
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(private_dir.join(lock_name))?;
    lock.lock()?;
    let raw = store.get_secret(credential_id)?.ok_or_else(error)?;
    let mut record: StoredCredentials = serde_json::from_str(&raw).map_err(|_| error())?;
    if record.issuer != ISSUER
        || record.client_id.is_empty()
        || record.client_id == DYNAMIC_CLIENT
        || record.subject.is_empty()
    {
        return Err(error());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| error())?
        .as_secs();
    if record
        .saved_at_unix
        .saturating_add(record.tokens.expires_in)
        > now.saturating_add(60)
    {
        return Ok(());
    }
    let refresh_token = record
        .tokens
        .refresh_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(error)?;
    let response = client
        .post(token_endpoint)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", record.client_id.as_str()),
            ("refresh_token", refresh_token),
            ("resource", RESOURCE),
        ])
        .send()
        .map_err(|_| error())?;
    if !response.status().is_success() {
        return Err(error());
    }
    let fresh: RefreshResponse = response.json().map_err(|_| error())?;
    if fresh.access_token.is_empty()
        || fresh.refresh_token.is_empty()
        || fresh.expires_in == 0
        || !fresh.token_type.eq_ignore_ascii_case("bearer")
    {
        return Err(error());
    }
    record.tokens.access_token = fresh.access_token;
    record.tokens.refresh_token = Some(fresh.refresh_token);
    record.tokens.expires_in = fresh.expires_in;
    record.tokens.token_type = fresh.token_type;
    if let Some(scope) = fresh.scope {
        record.tokens.scope = scope;
    }
    record.saved_at_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| error())?
        .as_secs();
    let serialized = serde_json::to_string(&record).map_err(|_| error())?;
    store.set_secret(credential_id, &serialized)?;
    Ok(())
}

/// ChatGPT plan access through the documented public Responses API.
pub struct ChatGptOAuthAdapter {
    config: meh_core::ProviderConfig,
    store: std::sync::Arc<dyn meh_config::credentials::CredentialStore>,
    private_dir: std::path::PathBuf,
    client: reqwest::blocking::Client,
    base_url: String,
    usage_client: crate::reset_credits::CodexUsageClient,
    effort: std::sync::atomic::AtomicU8,
}
impl ChatGptOAuthAdapter {
    pub fn new(
        config: meh_core::ProviderConfig,
        store: std::sync::Arc<dyn meh_config::credentials::CredentialStore>,
        private_dir: std::path::PathBuf,
    ) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .map_err(|_| MehError::Config("cannot initialize Responses client".into()))?;
        Ok(Self {
            config,
            store,
            private_dir,
            client,
            base_url: RESOURCE.into(),
            usage_client: crate::reset_credits::CodexUsageClient::new(),
            effort: std::sync::atomic::AtomicU8::new(meh_core::ReasoningEffort::Auto.as_u8()),
        })
    }
    pub fn with_usage_client(mut self, client: crate::reset_credits::CodexUsageClient) -> Self {
        self.usage_client = client;
        self
    }
    fn error(&self, message: &str) -> MehError {
        MehError::ProviderUnavailable {
            provider: self.config.id.clone(),
            message: message.into(),
        }
    }
    fn access_token(&self) -> Result<String> {
        refresh_stored_credentials(self.store.as_ref(), &self.private_dir, &self.config.id)?;
        let raw = self
            .store
            .get_secret(&self.config.id)?
            .ok_or_else(|| self.error("ChatGPT sign-in required"))?;
        let record: StoredCredentials = serde_json::from_str(&raw)
            .map_err(|_| self.error("invalid ChatGPT credential record"))?;
        if record.issuer != ISSUER
            || record.subject.is_empty()
            || !plan_permission_granted(&record.tokens.scope)
        {
            return Err(self.error("ChatGPT plan permission is not enabled"));
        }
        Ok(record.tokens.access_token)
    }
    fn check_response(
        &self,
        response: reqwest::blocking::Response,
    ) -> Result<reqwest::blocking::Response> {
        if response.status().as_u16() == 429 {
            return Err(MehError::RateLimited {
                provider: self.config.id.clone(),
                retry_after_secs: None,
                message: "ChatGPT plan usage limit".into(),
            });
        }
        if !response.status().is_success() {
            return Err(self.error(&format!(
                "Responses API returned HTTP {}",
                response.status().as_u16()
            )));
        }
        Ok(response)
    }
    pub fn complete_stream(
        &self,
        request: crate::CompletionRequest,
        mut callback: impl FnMut(&str),
    ) -> Result<crate::CompletionResponse> {
        self.stream_conversation(
            crate::ConversationRequest {
                model: request.model,
                system_prompt: request.system_prompt,
                messages: vec![crate::ConversationMessage::User {
                    text: request.prompt,
                }],
            },
            &[],
            &mut |delta| {
                if let crate::StreamDelta::Text(text) = delta {
                    callback(text);
                }
            },
        )
    }

    fn stream_conversation(
        &self,
        request: crate::ConversationRequest,
        tools: &[crate::ToolDefinition],
        on_delta: &mut dyn FnMut(crate::StreamDelta<'_>),
    ) -> Result<crate::CompletionResponse> {
        use std::io::BufRead;
        let mut input = Vec::new();
        for message in request.messages {
            match message {
                crate::ConversationMessage::User { text } => {
                    input.push(serde_json::json!({"role":"user", "content":text}))
                }
                crate::ConversationMessage::Assistant {
                    text,
                    tool_calls,
                    provider_items,
                } => {
                    // Replay this API's own output items verbatim (they carry encrypted
                    // reasoning); turns produced by other models use the portable form.
                    if provider_items.iter().any(is_responses_item) {
                        if provider_items
                            .iter()
                            .any(|item| !item.is_object() || !item["type"].is_string())
                        {
                            return Err(MehError::Config("invalid Responses history item".into()));
                        }
                        input.extend(provider_items);
                        continue;
                    }
                    if !text.is_empty() {
                        input.push(serde_json::json!({"role":"assistant", "content":text}));
                    }
                    for call in tool_calls {
                        input.push(serde_json::json!({"type":"function_call", "call_id":call.id, "namespace":"meh", "name":call.name, "arguments":call.arguments}));
                    }
                }
                crate::ConversationMessage::ToolResult {
                    tool_call_id,
                    content,
                    is_error,
                } => {
                    if tool_call_id.is_empty() {
                        return Err(MehError::Config("tool result requires a call id".into()));
                    }
                    let output = if is_error {
                        format!("Tool error: {content}")
                    } else {
                        content
                    };
                    input.push(serde_json::json!({"type":"function_call_output", "call_id":tool_call_id, "output":output}));
                }
            }
        }
        if input.is_empty() {
            return Err(MehError::Config(
                "conversation input must not be empty".into(),
            ));
        }
        let token = self.access_token()?;
        let mut body = serde_json::json!({"model": request.model, "input": input, "store": false, "stream": true});
        let effort = meh_core::ReasoningEffort::from_u8(
            self.effort.load(std::sync::atomic::Ordering::Acquire),
        );
        if let Some(level) = effort.openai_api_value() {
            body["reasoning"] = serde_json::json!({"effort": level});
        }
        if let Some(system) = request.system_prompt {
            body["instructions"] = serde_json::Value::String(system);
        }
        if !tools.is_empty() {
            let mut names = std::collections::HashSet::new();
            let mut functions = Vec::new();
            for tool in tools {
                if tool.name.is_empty()
                    || !tool
                        .name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                    || !names.insert(tool.name.as_str())
                    || tool.input_schema["type"] != "object"
                {
                    return Err(MehError::Config(
                        "invalid or duplicate tool definition".into(),
                    ));
                }
                functions.push(serde_json::json!({"type":"function", "name":tool.name, "description":tool.description, "parameters":tool.input_schema, "strict":false}));
            }
            body["tools"] = serde_json::json!([{ "type":"namespace", "name":"meh", "description":"Meow Harness local tools", "tools":functions }]);
        }
        let response = self.check_response(
            self.client
                .post(format!("{}/responses", self.base_url))
                .bearer_auth(token)
                .json(&body)
                .send()
                .map_err(|_| self.error("Responses request failed"))?,
        )?;
        let mut out = crate::CompletionResponse {
            text: String::new(),
            usage: meh_core::TokenUsage::default(),
            provider_items: vec![],
            tool_calls: vec![],
        };
        let mut data = String::new();
        let mut completed = false;
        let mut output_items = std::collections::BTreeMap::new();
        let mut handle = |data: &str| -> Result<()> {
            let event: serde_json::Value = serde_json::from_str(data)
                .map_err(|_| self.error("invalid Responses stream event"))?;
            match event["type"].as_str() {
                Some("response.output_text.delta") => {
                    if let Some(text) = event["delta"].as_str() {
                        out.text.push_str(text);
                        on_delta(crate::StreamDelta::Text(text));
                    }
                }
                Some("response.reasoning_summary_text.delta") => {
                    if let Some(text) = event["delta"].as_str() {
                        on_delta(crate::StreamDelta::Reasoning(text));
                    }
                }
                Some("response.output_item.done") => {
                    let index = event["output_index"]
                        .as_u64()
                        .ok_or_else(|| self.error("output item has no index"))?;
                    let item = event
                        .get("item")
                        .filter(|item| item.is_object() && item["type"].is_string())
                        .ok_or_else(|| self.error("invalid output item"))?;
                    if output_items.insert(index, item.clone()).is_some() {
                        return Err(self.error("duplicate output item index"));
                    }
                }
                Some("response.completed") => {
                    completed = true;
                    if output_items.is_empty() {
                        if let Some(items) = event["response"]["output"].as_array() {
                            for (index, item) in items.iter().enumerate() {
                                output_items.insert(index as u64, item.clone());
                            }
                        }
                    }
                    let usage = &event["response"]["usage"];
                    out.usage.input_tokens = usage["input_tokens"].as_u64().unwrap_or(0);
                    out.usage.output_tokens = usage["output_tokens"].as_u64().unwrap_or(0);
                    out.usage.cache_read_tokens = usage["input_tokens_details"]["cached_tokens"]
                        .as_u64()
                        .unwrap_or(0);
                    out.usage.reasoning_tokens = usage["output_tokens_details"]["reasoning_tokens"]
                        .as_u64()
                        .unwrap_or(0);
                }
                Some("response.failed") | Some("response.incomplete") | Some("error") => {
                    let code = event["response"]["error"]["code"]
                        .as_str()
                        .or_else(|| event["error"]["code"].as_str());
                    if matches!(
                        code,
                        Some(
                            "subscription_sharing_usage_limit_exceeded"
                                | "subscription_sharing_usage_unavailable"
                        )
                    ) {
                        return Err(MehError::RateLimited {
                            provider: self.config.id.clone(),
                            retry_after_secs: None,
                            message: "ChatGPT plan usage limit".into(),
                        });
                    }
                    return Err(self.error("Responses stream failed or was incomplete"));
                }
                _ => {}
            }
            Ok(())
        };
        for line in std::io::BufReader::new(response).lines() {
            let line = line.map_err(|_| self.error("Responses stream read failed"))?;
            if line.is_empty() {
                if !data.is_empty() {
                    handle(&data)?;
                    data.clear();
                }
            } else if let Some(part) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(part.strip_prefix(' ').unwrap_or(part));
            }
        }
        if !data.is_empty() {
            handle(&data)?;
        }
        drop(handle);
        if !completed {
            return Err(self.error("Responses stream ended before completion"));
        }
        if output_items
            .keys()
            .copied()
            .enumerate()
            .any(|(position, index)| index != position as u64)
        {
            return Err(self.error("Responses stream is missing output items"));
        }
        for item in output_items.into_values() {
            if item["type"] == "function_call" {
                let id = item["call_id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| self.error("function call is missing call_id"))?;
                let name = item["name"]
                    .as_str()
                    .filter(|name| tools.iter().any(|tool| tool.name == *name))
                    .ok_or_else(|| self.error("unknown function call"))?;
                if item
                    .get("namespace")
                    .and_then(|v| v.as_str())
                    .is_some_and(|ns| ns != "meh")
                {
                    return Err(self.error("unexpected function namespace"));
                }
                let arguments = item["arguments"]
                    .as_str()
                    .ok_or_else(|| self.error("function call is missing arguments"))?;
                if !serde_json::from_str::<serde_json::Value>(arguments)
                    .is_ok_and(|v| v.is_object())
                {
                    return Err(self.error("invalid function arguments"));
                }
                if out.tool_calls.iter().any(|call| call.id == id) {
                    return Err(self.error("duplicate function call id"));
                }
                out.tool_calls.push(crate::ToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments: arguments.into(),
                });
            }
            out.provider_items.push(item);
        }
        Ok(out)
    }
}
impl crate::ProviderAdapter for ChatGptOAuthAdapter {
    fn config(&self) -> &meh_core::ProviderConfig {
        &self.config
    }
    fn set_effort(&self, effort: meh_core::ReasoningEffort) {
        self.effort
            .store(effort.as_u8(), std::sync::atomic::Ordering::Release);
    }
    fn health_check(&self) -> Result<meh_core::ProviderStatus> {
        if !self.config.enabled {
            return Ok(meh_core::ProviderStatus::Disabled);
        }
        match self.list_models() {
            Ok(_) => Ok(meh_core::ProviderStatus::Ready),
            Err(MehError::RateLimited {
                retry_after_secs, ..
            }) => Ok(meh_core::ProviderStatus::RateLimited {
                window: "ChatGPT plan".into(),
                remaining_secs: retry_after_secs,
                reset_at_unix: None,
                reason: None,
            }),
            Err(e) => Err(e),
        }
    }
    fn list_models(&self) -> Result<Vec<meh_core::ModelInfo>> {
        let token = self.access_token()?;
        let response = self.check_response(
            self.client
                .get(format!("{}/models", self.base_url))
                .bearer_auth(token)
                .send()
                .map_err(|_| self.error("model discovery failed"))?,
        )?;
        let data: serde_json::Value = response
            .json()
            .map_err(|_| self.error("invalid model list"))?;
        let models = data["models"]
            .as_array()
            .ok_or_else(|| self.error("invalid model list"))?;
        Ok(models
            .iter()
            .filter(|m| m["visibility"] == "list")
            .filter_map(|m| {
                m["slug"].as_str().map(|id| {
                    meh_core::enrich_model_info(meh_core::ModelInfo {
                        id: id.into(),
                        display_name: m["display_name"].as_str().map(str::to_owned),
                        context_window: None,
                        supports_tools: false,
                        supports_vision: false,
                        supports_reasoning: false,
                        pricing: None,
                        summary: None,
                    })
                })
            })
            .collect())
    }
    fn complete_conversation(
        &self,
        request: crate::ConversationRequest,
        tools: &[crate::ToolDefinition],
    ) -> Result<crate::CompletionResponse> {
        self.complete_conversation_streamed(request, tools, &mut |_| {})
    }
    fn complete_conversation_streamed(
        &self,
        request: crate::ConversationRequest,
        tools: &[crate::ToolDefinition],
        on_delta: &mut dyn FnMut(crate::StreamDelta<'_>),
    ) -> Result<crate::CompletionResponse> {
        self.stream_conversation(request, tools, on_delta)
    }
    fn complete_streamed(
        &self,
        request: crate::CompletionRequest,
        callback: &mut dyn FnMut(&str),
    ) -> Result<crate::CompletionResponse> {
        self.complete_stream(request, callback)
    }
    fn complete(&self, request: crate::CompletionRequest) -> Result<crate::CompletionResponse> {
        self.complete_stream(request, |_| {})
    }
}

/// Decide recovery from a token endpoint error without exposing or deleting tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshRecovery {
    /// The refresh token is unusable; clear that token set and ask to sign in again.
    Reauthorize,
    /// The issued client configuration must be corrected.
    FixClient,
    /// Preserve credentials and retry later or inspect the service error.
    PreserveCredentials,
}
pub fn refresh_recovery(error_code: &str) -> RefreshRecovery {
    match error_code {
        "invalid_grant"
        | "invalid_refresh_token"
        | "token_expired"
        | "refresh_token_expired"
        | "refresh_token_invalidated"
        | "refresh_token_reused" => RefreshRecovery::Reauthorize,
        "invalid_client" => RefreshRecovery::FixClient,
        _ => RefreshRecovery::PreserveCredentials,
    }
}
/// Scope from the token response, never from the callback or an unverified token.
pub fn plan_permission_granted(granted_scope: &str) -> bool {
    granted_scope
        .split_whitespace()
        .any(|scope| scope == "chatgpt.tokens.use.direct")
}

impl crate::UsageTracker for ChatGptOAuthAdapter {
    fn fetch_usage(&self) -> Result<meh_core::UsageSnapshot> {
        let token = self.access_token()?;
        let account = crate::reset_credits::chatgpt_account_id(&token);
        self.usage_client.fetch_usage(
            &self.config.id,
            &token,
            account.as_deref(),
            time::OffsetDateTime::now_utc().unix_timestamp(),
        )
    }
    fn use_reset_ticket(&self, ticket_id: &str) -> Result<meh_core::UsageSnapshot> {
        let token = self.access_token()?;
        let account = crate::reset_credits::chatgpt_account_id(&token);
        self.usage_client
            .consume(&self.config.id, &token, account.as_deref(), ticket_id)?;
        Ok(crate::reset_credits::snapshot_after_reset(
            &self.config.id,
            self.fetch_usage(),
        ))
    }
}

/// Output item types produced by the Responses API (as opposed to Anthropic thinking blocks).
fn is_responses_item(item: &serde_json::Value) -> bool {
    matches!(
        item["type"].as_str(),
        Some("message" | "reasoning" | "function_call")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn temp_dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("meh-oauth-test-{}", uuid::Uuid::new_v4()))
    }
    fn saved_record(expires: u64) -> String {
        serde_json::json!({"issuer":ISSUER,"client_id":"client","subject":"subject", "saved_at_unix":0,"tokens":{"access_token":"old-access","refresh_token":"old-refresh","id_token":"saved-identity","token_type":"Bearer","expires_in":expires,"scope":"openid chatgpt.tokens.use.direct"}}).to_string()
    }
    fn mock_server(body: String, status: &str) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let status = status.to_owned();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&request[..end]);
                    let len = head
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .and_then(|v| v.parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            write!(stream,"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
            String::from_utf8(request).unwrap()
        });
        (url, worker)
    }
    #[test]
    fn host_id_is_stable_and_loopback_callback_works() {
        use meh_config::credentials::InMemoryCredentialStore;
        use std::io::{Read, Write};
        let dir = temp_dir();
        let store = InMemoryCredentialStore::default();
        let host = load_or_create_host_id(&store, &dir).unwrap();
        assert_eq!(host, load_or_create_host_id(&store, &dir).unwrap());
        let listener = LoopbackListener::bind().unwrap();
        let attempt = AuthorizationAttempt::new(listener.redirect_uri(), &host, None).unwrap();
        let params: HashMap<_, _> = attempt
            .authorization_url()
            .query_pairs()
            .into_owned()
            .collect();
        let port = listener.listener.local_addr().unwrap().port();
        assert_eq!(
            listener.login_url(),
            format!("http://127.0.0.1:{port}/login")
        );
        let expected_auth_url = attempt.authorization_url().as_str().to_string();
        let state = params["state"].clone();
        let worker = std::thread::spawn(move || {
            // 1. Browser hits short /login URL and receives 302 redirect to exact authorize URL.
            let mut login_sock = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(login_sock, "GET /login HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
            let mut login_resp = String::new();
            login_sock.read_to_string(&mut login_resp).unwrap();
            assert!(
                login_resp.starts_with("HTTP/1.1 302 Found\r\n"),
                "{login_resp}"
            );
            assert!(
                login_resp.contains(&format!("Location: {expected_auth_url}\r\n")),
                "{login_resp}"
            );

            // 2. Browser requests /favicon.ico — must be ignored with 404 without aborting flow.
            let mut fav_sock = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(
                fav_sock,
                "GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
            )
            .unwrap();
            let mut fav_resp = String::new();
            fav_sock.read_to_string(&mut fav_resp).unwrap();
            assert!(
                fav_resp.starts_with("HTTP/1.1 404 Not Found\r\n"),
                "{fav_resp}"
            );

            // 3. OpenAI redirects back to /auth/callback with code & state.
            let mut socket = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(socket, "GET /auth/callback?code=code&client_id=issued&state={} HTTP/1.1\r\nHost: localhost\r\n\r\n", state).unwrap();
            let mut response = String::new();
            socket.read_to_string(&mut response).unwrap();
            response
        });
        let validated = listener
            .receive(attempt, std::time::Duration::from_secs(2))
            .unwrap();
        assert_eq!(validated.client_id, "issued");
        assert!(worker.join().unwrap().contains("200 OK"));
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn refresh_rotates_and_preserves_credentials_on_failure() {
        use meh_config::credentials::{CredentialStore, InMemoryCredentialStore};
        let dir = temp_dir();
        let store = InMemoryCredentialStore::default();
        let old = saved_record(1);
        store.set_secret("p", &old).unwrap();
        let response = serde_json::json!({"access_token":"new-access","refresh_token":"new-refresh","token_type":"Bearer","expires_in":3600}).to_string();
        let (url, worker) = mock_server(response, "200 OK");
        let client = reqwest::blocking::Client::new();
        refresh_using(&store, &dir, "p", &client, &url).unwrap();
        let req = worker.join().unwrap();
        assert!(req.contains("refresh_token=old-refresh"));
        let saved = store.get_secret("p").unwrap().unwrap();
        let record: StoredCredentials = serde_json::from_str(&saved).unwrap();
        assert_eq!(record.tokens.refresh_token.as_deref(), Some("new-refresh"));
        assert_eq!(record.tokens.scope, "openid chatgpt.tokens.use.direct");
        // The second process rechecks after locking and does not rotate again.
        refresh_using(&store, &dir, "p", &client, "http://127.0.0.1:1").unwrap();
        store.set_secret("p", &old).unwrap();
        let (url, worker) = mock_server("{}".into(), "503 Service Unavailable");
        assert!(refresh_using(&store, &dir, "p", &client, &url).is_err());
        worker.join().unwrap();
        assert_eq!(
            store.get_secret("p").unwrap().as_deref(),
            Some(old.as_str())
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn responses_stream_requires_completed_event_and_uses_plan_endpoint_contract() {
        use crate::ProviderAdapter;
        use meh_config::credentials::{CredentialStore, InMemoryCredentialStore};
        let dir = temp_dir();
        let store = std::sync::Arc::new(InMemoryCredentialStore::default());
        store.set_secret("p", &saved_record(u64::MAX)).unwrap();
        let config = meh_core::ProviderConfig {
            id: "p".into(),
            display_name: "p".into(),
            kind: meh_core::ProviderKind::ChatGptOAuth,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: meh_core::AuthMethod::OAuthPkce,
            reset_ticket_supported: false,
        };
        let mut adapter = ChatGptOAuthAdapter::new(config, store, dir.clone()).unwrap();
        let body = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":2,\"output_tokens\":3}}}\n\n";
        let (url, worker) = mock_server(body.into(), "200 OK");
        adapter.base_url = url;
        let request = || crate::CompletionRequest {
            model: "m".into(),
            system_prompt: None,
            prompt: "hi".into(),
        };
        let response = adapter.complete(request()).unwrap();
        assert_eq!(response.text, "hello");
        assert_eq!(response.usage.output_tokens, 3);
        let sent = worker.join().unwrap();
        assert!(sent.starts_with("POST /responses"));
        assert!(sent
            .to_ascii_lowercase()
            .contains("authorization: bearer old-access"));
        let body: serde_json::Value =
            serde_json::from_str(sent.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        let (url, worker) = mock_server("data: {\"type\":\"response.output_text.delta\",\"delta\":\"next\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{}}\n\n".into(), "200 OK");
        adapter.base_url = url;
        let response = adapter
            .complete_conversation(
                crate::ConversationRequest {
                    model: "m".into(),
                    system_prompt: Some("project rules".into()),
                    messages: vec![
                        crate::ConversationMessage::User {
                            text: "first".into(),
                        },
                        crate::ConversationMessage::Assistant {
                            text: "answer".into(),
                            tool_calls: vec![],
                            provider_items: vec![],
                        },
                        crate::ConversationMessage::User {
                            text: "second".into(),
                        },
                    ],
                },
                &[],
            )
            .unwrap();
        assert_eq!(response.text, "next");
        let sent = worker.join().unwrap();
        let body: serde_json::Value =
            serde_json::from_str(sent.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["instructions"], "project rules");
        assert_eq!(body["input"].as_array().unwrap().len(), 3);
        assert_eq!(body["input"][1]["role"], "assistant");
        assert_eq!(body["input"][2]["content"], "second");
        assert!(body["input"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["role"] != "system"));
        let (url, worker) = mock_server(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n".into(),
            "200 OK",
        );
        adapter.base_url = url;
        assert!(adapter.complete(request()).is_err());
        worker.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn stateless_function_call_replays_ordered_output_and_result() {
        use crate::{ConversationMessage, ConversationRequest, ProviderAdapter, ToolDefinition};
        use meh_config::credentials::{CredentialStore, InMemoryCredentialStore};
        let dir = temp_dir();
        let store = std::sync::Arc::new(InMemoryCredentialStore::default());
        store.set_secret("p", &saved_record(u64::MAX)).unwrap();
        let config = meh_core::ProviderConfig {
            id: "p".into(),
            display_name: "p".into(),
            kind: meh_core::ProviderKind::ChatGptOAuth,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: meh_core::AuthMethod::OAuthPkce,
            reset_ticket_supported: false,
        };
        let mut adapter = ChatGptOAuthAdapter::new(config, store, dir.clone()).unwrap();
        let tool = ToolDefinition {
            name: "read_file".into(),
            description: "Read file".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"path":{"type":"string"}}}),
        };
        let reasoning = serde_json::json!({"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"opaque"});
        let function = serde_json::json!({"type":"function_call","id":"fc_1","call_id":"call_1","namespace":"meh","name":"read_file","arguments":"{\"path\":\"x\"}"});
        let body = format!("data: {}\n\ndata: {}\n\ndata: {{\"type\":\"response.completed\",\"response\":{{}}}}\n\n", serde_json::json!({"type":"response.output_item.done","output_index":0,"item":reasoning}), serde_json::json!({"type":"response.output_item.done","output_index":1,"item":function}));
        let (url, worker) = mock_server(body, "200 OK");
        adapter.base_url = url;
        let mut request = ConversationRequest {
            model: "m".into(),
            system_prompt: Some("rules".into()),
            messages: vec![ConversationMessage::User {
                text: "read x".into(),
            }],
        };
        let first = adapter
            .complete_conversation(request.clone(), std::slice::from_ref(&tool))
            .unwrap();
        assert_eq!(first.tool_calls.len(), 1);
        assert_eq!(first.tool_calls[0].name, "read_file");
        let sent = worker.join().unwrap();
        let encoded: serde_json::Value =
            serde_json::from_str(sent.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(encoded["tools"][0]["type"], "namespace");
        assert_eq!(encoded["tools"][0]["tools"][0]["name"], "read_file");
        request.messages.push(ConversationMessage::Assistant {
            text: first.text,
            tool_calls: first.tool_calls,
            provider_items: first.provider_items,
        });
        request.messages.push(ConversationMessage::ToolResult {
            tool_call_id: "call_1".into(),
            content: "file contents".into(),
            is_error: false,
        });
        let (url, worker) = mock_server("data: {\"type\":\"response.output_text.delta\",\"delta\":\"done\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{}}\n\n".into(), "200 OK");
        adapter.base_url = url;
        assert_eq!(
            adapter
                .complete_conversation(request, &[tool])
                .unwrap()
                .text,
            "done"
        );
        let sent = worker.join().unwrap();
        let encoded: serde_json::Value =
            serde_json::from_str(sent.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(encoded["input"][1], reasoning);
        assert_eq!(encoded["input"][2], function);
        assert_eq!(encoded["input"][3]["type"], "function_call_output");
        assert_eq!(encoded["input"][3]["call_id"], "call_1");
        assert_eq!(encoded["input"][3]["output"], "file contents");
        std::fs::remove_dir_all(dir).unwrap();
    }
    fn signed_token(nonce: &str, aud: &str, exp: u64) -> String {
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some("test-key".into());
        let claims = serde_json::json!({"iss": ISSUER, "sub": "subject-1", "aud": aud, "exp": exp, "nonce": nonce});
        let key =
            jsonwebtoken::EncodingKey::from_rsa_pem(include_bytes!("testdata/oauth_test_key.pem"))
                .unwrap();
        jsonwebtoken::encode(&header, &claims, &key).unwrap()
    }
    #[test]
    fn verifies_signed_identity_and_rejects_invalid_claims() {
        let keys: serde_json::Value =
            serde_json::from_str(include_str!("testdata/oauth_test_jwks.json")).unwrap();
        let expiry = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        let token = signed_token("nonce", "client", expiry);
        assert_eq!(
            verify_identity(&token, &keys, "client", "nonce").unwrap(),
            "subject-1"
        );
        assert!(verify_identity(&token, &keys, "client", "other").is_err());
        assert!(verify_identity(&token, &keys, "wrong", "nonce").is_err());
        assert!(verify_identity(
            &signed_token("nonce", "client", 1),
            &keys,
            "client",
            "nonce"
        )
        .is_err());
        let mut wrong_key = keys.clone();
        wrong_key["keys"][0]["kid"] = serde_json::json!("other");
        assert!(verify_identity(&token, &wrong_key, "client", "nonce").is_err());
    }
    #[test]
    fn exchanges_and_stores_only_verified_identity() {
        use meh_config::credentials::{CredentialStore, InMemoryCredentialStore};
        use std::{
            io::{Read, Write},
            net::TcpListener,
            thread,
        };
        let run = |nonce: &str, expected: Option<&str>, existing: Option<&str>| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let expiry = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + 3600;
            let jwt = signed_token(nonce, "client", expiry);
            let token_body = serde_json::json!({"access_token":"access", "refresh_token":"refresh", "id_token":jwt, "token_type":"Bearer", "expires_in":3600, "scope":"openid chatgpt.tokens.use.direct"}).to_string();
            let worker = thread::spawn(move || {
                let mut token_request = String::new();
                for i in 0..2 {
                    let (mut socket, _) = listener.accept().unwrap();
                    socket
                        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                        .unwrap();
                    let mut request = Vec::new();
                    let mut buf = [0; 4096];
                    loop {
                        let n = socket.read(&mut buf).unwrap();
                        if n == 0 {
                            break;
                        }
                        request.extend_from_slice(&buf[..n]);
                        if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&request[..end]);
                            let len = head
                                .lines()
                                .find_map(|line| {
                                    line.to_ascii_lowercase()
                                        .strip_prefix("content-length: ")
                                        .and_then(|v| v.parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if request.len() >= end + 4 + len {
                                break;
                            }
                        }
                    }
                    if i == 0 {
                        token_request = String::from_utf8(request).unwrap();
                    }
                    let body = if i == 0 {
                        token_body.as_str()
                    } else {
                        include_str!("testdata/oauth_test_jwks.json")
                    };
                    write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
                }
                token_request
            });
            let callback = ValidatedCallback {
                code: "code".into(),
                client_id: "client".into(),
                code_verifier: "verifier".into(),
                nonce: "nonce".into(),
                redirect_uri: "http://127.0.0.1:1455/auth/callback".into(),
            };
            let store = InMemoryCredentialStore::default();
            if let Some(value) = existing {
                store.set_secret("p", value).unwrap();
            }
            let result = callback.exchange_and_store_using(
                &reqwest::blocking::Client::new(),
                &format!("{base}/token"),
                &format!("{base}/jwks"),
                &store,
                "p",
                expected,
            );
            let saved = store.get_secret("p").unwrap();
            let request = worker.join().unwrap();
            assert!(request.contains("grant_type=authorization_code"));
            assert!(request.contains("code_verifier=verifier"));
            (result, saved)
        };
        let (result, saved) = run("nonce", Some("subject-1"), None);
        assert!(result.unwrap().plan_usage_enabled);
        assert!(saved.unwrap().contains("refresh"));
        let (result, saved) = run("wrong", None, None);
        assert!(result.is_err());
        assert!(saved.is_none());
        let (result, saved) = run("nonce", Some("other"), None);
        assert!(result.is_err());
        assert!(saved.is_none());
        let old = r#"{"issuer":"https://auth.openai.com","subject":"other","client_id":"client"}"#;
        let (result, saved) = run("nonce", None, Some(old));
        assert!(result.is_err());
        assert_eq!(saved.as_deref(), Some(old));
    }
    #[test]
    fn refresh_and_scope_recovery() {
        assert_eq!(
            refresh_recovery("invalid_grant"),
            RefreshRecovery::Reauthorize
        );
        assert_eq!(
            refresh_recovery("invalid_client"),
            RefreshRecovery::FixClient
        );
        assert_eq!(
            refresh_recovery("temporarily_unavailable"),
            RefreshRecovery::PreserveCredentials
        );
        assert!(!plan_permission_granted(
            "openid profile chatgpt.tokens.use.direct-extra"
        ));
        assert!(plan_permission_granted("openid chatgpt.tokens.use.direct"));
    }
    #[test]
    fn pkce_rfc_vector() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
    #[test]
    fn registration_and_callback_require_state_and_issued_client() {
        let attempt =
            AuthorizationAttempt::new("http://127.0.0.1:1455/auth/callback", "urn:uuid:abc", None)
                .unwrap();
        let params: HashMap<_, _> = attempt
            .authorization_url()
            .query_pairs()
            .into_owned()
            .collect();
        assert_eq!(params["client_id"], DYNAMIC_CLIENT);
        assert_eq!(params["resource"], RESOURCE);
        assert!(params["scope"]
            .split_whitespace()
            .any(|s| s == "chatgpt.tokens.use.direct"));
        let callback = format!(
            "http://127.0.0.1:1455/auth/callback?code=abc&client_id=oaiapp_1&state={}",
            params["state"]
        );
        let result = attempt.validate_callback(&callback).unwrap();
        assert_eq!(result.client_id, "oaiapp_1");
        assert_eq!(challenge(&result.code_verifier), params["code_challenge"]);
        let invalid =
            AuthorizationAttempt::new("http://127.0.0.1:1455/auth/callback", "urn:uuid:abc", None)
                .unwrap();
        assert!(invalid
            .validate_callback(
                "http://127.0.0.1:1455/auth/callback?code=a&client_id=oaiapp_1&state=wrong"
            )
            .is_err());
    }
    #[test]
    fn rejects_callback_client_substitution_and_non_loopback() {
        assert!(
            AuthorizationAttempt::new("http://localhost:1455/auth/callback", "host", None).is_err()
        );
        let attempt = AuthorizationAttempt::new(
            "http://127.0.0.1:1455/auth/callback",
            "host",
            Some("oaiapp_1"),
        )
        .unwrap();
        let params: HashMap<_, _> = attempt
            .authorization_url()
            .query_pairs()
            .into_owned()
            .collect();
        assert!(!params.contains_key("agent_name_hint"));
        let callback = format!(
            "http://127.0.0.1:1455/auth/callback?code=a&client_id=oaiapp_2&state={}",
            params["state"]
        );
        assert!(attempt.validate_callback(&callback).is_err());
    }
}
