use crate::store::Store;
use anyhow::{anyhow, Context, Result};
use axum::{
    extract::{Query, State},
    http::{header, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
    Router,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, Mutex};
use uuid::Uuid;

const DEFAULT_ORIGIN: &str = "https://tokenrhythm.studio";
const DEFAULT_CLIENT_ID: &str = "opensquilla-desktop";
const DEFAULT_INTEGRATION_APP: &str = "opensquilla";
const OAUTH_SCOPES: &str =
    "profile.read wallet.read managed_key.read managed_key.obtain session.revoke offline_access";
const LOGIN_TIMEOUT_SECS: u64 = 300;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_ms: i64,
    pub account_id: String,
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedKey {
    pub secret: String,
    pub key_id: String,
    pub generation: i64,
    pub account_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccountLinks {
    pub account: Option<String>,
    pub usage: Option<String>,
    pub recharge: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountProfile {
    pub account_id: String,
    pub session_id: String,
    pub display_name: String,
    pub masked_phone: String,
    #[serde(default)]
    pub links: AccountLinks,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountWallet {
    pub currency: String,
    pub available: String,
    pub recharge: String,
    pub bonus: String,
    pub as_of: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedTokenRhythmAccount {
    pub installation_id: String,
    pub tokens: Option<OAuthTokens>,
    pub managed_key: Option<ManagedKey>,
    pub profile: Option<AccountProfile>,
    pub wallet: Option<AccountWallet>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenRhythmAccountView {
    pub status: String,
    pub origin: String,
    pub client_id: String,
    pub authorize_url: Option<String>,
    pub login_expires_at: Option<i64>,
    pub profile: Option<AccountProfile>,
    pub wallet: Option<AccountWallet>,
    pub key_ready: bool,
    pub key_masked: Option<String>,
    pub error: Option<String>,
}

struct PendingAttempt {
    state: String,
    verifier: String,
    redirect_uri: String,
    authorize_url: String,
    expires_at_ms: i64,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

struct InnerState {
    status: String,
    saved: SavedTokenRhythmAccount,
    attempt: Option<PendingAttempt>,
    error: Option<String>,
    verified_at_ms: i64,
}

#[derive(Clone)]
pub struct TokenRhythmAccountManager {
    store: Store,
    http: reqwest::Client,
    origin: String,
    client_id: String,
    integration_app: String,
    gateway_base: String,
    inner: Arc<Mutex<InnerState>>,
}

impl TokenRhythmAccountManager {
    pub fn new(store: Store, http: reqwest::Client, gateway_base: String) -> Self {
        let origin = std::env::var("TOKENRHYTHM_ORIGIN")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_ORIGIN.to_string());
        let client_id = std::env::var("TOKENRHYTHM_OAUTH_CLIENT_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string());
        let integration_app = std::env::var("TOKENRHYTHM_INTEGRATION_APP")
            .ok()
            .map(|s| s.trim().trim_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_INTEGRATION_APP.to_string());

        let mut saved = store
            .get_tokenrhythm_account()
            .ok()
            .flatten()
            .unwrap_or_default();
        if saved.installation_id.trim().is_empty() {
            saved.installation_id = Uuid::new_v4().to_string();
            let _ = store.save_tokenrhythm_account(&saved);
        }

        let initial_status = if saved.tokens.is_some() {
            if saved.profile.is_some() && saved.managed_key.is_some() {
                "signed_in".to_string()
            } else {
                "verifying".to_string()
            }
        } else {
            "signed_out".to_string()
        };

        Self {
            store,
            http,
            origin,
            client_id,
            integration_app,
            gateway_base,
            inner: Arc::new(Mutex::new(InnerState {
                status: initial_status,
                saved,
                attempt: None,
                error: None,
                verified_at_ms: 0,
            })),
        }
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub async fn snapshot(&self) -> TokenRhythmAccountView {
        let g = self.inner.lock().await;
        self.build_view(&g)
    }

    pub async fn managed_key_secret(&self) -> Option<String> {
        let g = self.inner.lock().await;
        g.saved
            .managed_key
            .as_ref()
            .map(|k| k.secret.clone())
            .filter(|s| !s.trim().is_empty())
    }

    fn build_view(&self, g: &InnerState) -> TokenRhythmAccountView {
        let (authorize_url, login_expires_at) = match &g.attempt {
            Some(a) => (Some(a.authorize_url.clone()), Some(a.expires_at_ms)),
            None => (None, None),
        };
        let key_masked = g.saved.managed_key.as_ref().map(|k| mask_secret(&k.secret));
        TokenRhythmAccountView {
            status: g.status.clone(),
            origin: self.origin.clone(),
            client_id: self.client_id.clone(),
            authorize_url,
            login_expires_at,
            profile: g.saved.profile.clone(),
            wallet: g.saved.wallet.clone(),
            key_ready: g.saved.managed_key.is_some(),
            key_masked,
            error: g.error.clone(),
        }
    }

    fn api_url(&self, resource: &str) -> String {
        format!(
            "{}/api/v1/integrations/{}/{}",
            self.origin,
            self.integration_app,
            resource.trim_start_matches('/')
        )
    }

    /// Starts an OAuth 2.0 Authorization Code + PKCE (S256) flow on a temporary loopback port.
    pub async fn start_login(&self) -> Result<TokenRhythmAccountView> {
        let installation_id = {
            let mut g = self.inner.lock().await;
            if let Some(old) = g.attempt.take() {
                if let Some(tx) = old.shutdown_tx {
                    let _ = tx.send(());
                }
            }
            if g.saved.installation_id.trim().is_empty() {
                g.saved.installation_id = Uuid::new_v4().to_string();
                let _ = self.store.save_tokenrhythm_account(&g.saved);
            }
            g.saved.installation_id.clone()
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .context("failed to bind local OAuth callback port")?;
        let port = listener.local_addr()?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}/oauth/callback");

        let state = random_token();
        let verifier = random_token();
        let challenge = pkce_challenge(&verifier);
        let authorize_url = build_authorize_url(
            &self.origin,
            &self.client_id,
            &redirect_uri,
            &state,
            &challenge,
            &installation_id,
        );
        let expires_at_ms = Utc::now().timestamp_millis() + (LOGIN_TIMEOUT_SECS as i64) * 1000;
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

        {
            let mut g = self.inner.lock().await;
            g.status = "authorizing".to_string();
            g.error = None;
            g.attempt = Some(PendingAttempt {
                state: state.clone(),
                verifier,
                redirect_uri: redirect_uri.clone(),
                authorize_url: authorize_url.clone(),
                expires_at_ms,
                shutdown_tx: Some(shutdown_tx),
            });
        }

        let callback_state = CallbackState {
            manager: self.clone(),
            expected_state: state.clone(),
            gateway_base: self.gateway_base.clone(),
        };

        let app = Router::new()
            .route("/oauth/callback", get(oauth_callback_handler))
            .route("/oauth/done", get(oauth_done_handler))
            .with_state(callback_state);

        // Spawn temporary loopback server with timeout & manual cancellation
        let mgr_timeout = self.clone();
        let state_for_timeout = state.clone();
        tokio::spawn(async move {
            let server = axum::serve(listener, app).with_graceful_shutdown(async move {
                tokio::select! {
                    _ = shutdown_rx => {},
                    _ = tokio::time::sleep(Duration::from_secs(LOGIN_TIMEOUT_SECS)) => {
                        let mut g = mgr_timeout.inner.lock().await;
                        if g.attempt.as_ref().is_some_and(|a| a.state == state_for_timeout) {
                            g.attempt = None;
                            if g.status == "authorizing" {
                                g.status = if g.saved.tokens.is_some() { "signed_in" } else { "signed_out" }.into();
                                g.error = Some("登录授权超时，请重新点击「一键登录 TokenRhythm」".into());
                            }
                        }
                    }
                }
            });
            let _ = server.await;
        });

        Ok(self.snapshot().await)
    }

    pub async fn cancel_login(&self) -> TokenRhythmAccountView {
        let mut g = self.inner.lock().await;
        if let Some(old) = g.attempt.take() {
            if let Some(tx) = old.shutdown_tx {
                let _ = tx.send(());
            }
        }
        if g.status == "authorizing" {
            g.status = if g.saved.tokens.is_some() {
                "signed_in".to_string()
            } else {
                "signed_out".to_string()
            };
        }
        g.error = None;
        self.build_view(&g)
    }

    async fn handle_oauth_callback(&self, code: Option<String>, err: Option<String>, state: &str) {
        let attempt = {
            let mut g = self.inner.lock().await;
            let matches = g
                .attempt
                .as_ref()
                .is_some_and(|a| constant_time_eq(&a.state, state));
            if !matches {
                return;
            }
            let taken = g.attempt.take();
            if let Some(e) = err {
                g.status = if g.saved.tokens.is_some() {
                    "signed_in".into()
                } else {
                    "signed_out".into()
                };
                g.error = Some(format!("授权已取消或被拒绝 ({e})"));
                if let Some(mut a) = taken {
                    if let Some(tx) = a.shutdown_tx.take() {
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(3)).await;
                            let _ = tx.send(());
                        });
                    }
                }
                return;
            }
            g.status = "verifying".into();
            g.error = None;
            taken
        };

        let Some(mut attempt) = attempt else {
            return;
        };
        let shutdown_tx = attempt.shutdown_tx.take();
        // Shut down the ephemeral callback server shortly after redirecting to /oauth/done
        if let Some(tx) = shutdown_tx {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let _ = tx.send(());
            });
        }

        let Some(auth_code) = code.filter(|c| !c.trim().is_empty()) else {
            let mut g = self.inner.lock().await;
            g.status = "signed_out".into();
            g.error = Some("回调未包含授权码 code".into());
            return;
        };

        let mgr = self.clone();
        let redirect_uri = attempt.redirect_uri.clone();
        let verifier = attempt.verifier.clone();
        tokio::spawn(async move {
            if let Err(e) = mgr
                .complete_login(&auth_code, &redirect_uri, &verifier)
                .await
            {
                tracing::warn!("TokenRhythm OAuth completion failed: {e:#}");
                let mut g = mgr.inner.lock().await;
                g.status = if g.saved.tokens.is_some() {
                    "unverified".into()
                } else {
                    "error".into()
                };
                g.error = Some(e.to_string());
            }
        });
    }

    async fn complete_login(&self, code: &str, redirect_uri: &str, verifier: &str) -> Result<()> {
        let tokens = self
            .exchange_token(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect_uri),
                ("code_verifier", verifier),
            ])
            .await?;

        {
            let mut g = self.inner.lock().await;
            g.saved.tokens = Some(tokens);
            g.saved.managed_key = None;
            let _ = self.store.save_tokenrhythm_account(&g.saved);
        }

        self.verify_and_sync(true).await?;

        // Automatically refresh api_key on any existing TokenRhythm plans in the pool
        if let Some(secret) = self.managed_key_secret().await {
            self.sync_existing_tokenrhythm_plans(&secret);
        }
        Ok(())
    }

    fn sync_existing_tokenrhythm_plans(&self, secret: &str) {
        let Ok(plans) = self.store.list_plans() else {
            return;
        };
        let origin_lower = self.origin.to_ascii_lowercase();
        for mut plan in plans {
            if plan
                .base_url
                .trim()
                .to_ascii_lowercase()
                .starts_with(&origin_lower)
                && plan.api_key != secret
            {
                plan.api_key = secret.to_string();
                let _ = self.store.upsert_plan(&plan);
            }
        }
    }

    pub async fn verify_and_sync(&self, force: bool) -> Result<TokenRhythmAccountView> {
        let now_ms = Utc::now().timestamp_millis();
        {
            let g = self.inner.lock().await;
            if g.saved.tokens.is_none() {
                return Ok(self.build_view(&g));
            }
            if !force
                && g.status == "signed_in"
                && g.saved.managed_key.is_some()
                && now_ms - g.verified_at_ms < 60_000
            {
                return Ok(self.build_view(&g));
            }
        }

        // 1. Account profile
        let acct_json = match self.authed_json("account", reqwest::Method::GET).await {
            Ok(v) => v,
            Err(e) => {
                self.handle_auth_error(&e).await;
                return Err(e);
            }
        };

        let account_id = json_str(&acct_json, "account_id")?;
        let session_id = json_str(&acct_json, "session_id")?;
        let display_name = acct_json
            .get("display_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let masked_phone = acct_json
            .get("masked_phone")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let links = parse_links(acct_json.get("links"), &self.origin);
        let profile = AccountProfile {
            account_id: account_id.clone(),
            session_id,
            display_name,
            masked_phone,
            links,
        };

        // 2. Wallet (best-effort; don't block login if wallet call has transient hiccup)
        let wallet = match self.authed_json("wallet", reqwest::Method::GET).await {
            Ok(w) => parse_wallet(&w),
            Err(e) => {
                tracing::debug!("TokenRhythm wallet fetch failed: {e}");
                None
            }
        };

        // 3. Managed API key (reuse if active & same generation; otherwise obtain)
        let existing_key = {
            let g = self.inner.lock().await;
            g.saved.managed_key.clone()
        };
        let mut need_obtain = force || existing_key.is_none();
        if let Some(ref k) = existing_key {
            if !need_obtain {
                match self.authed_json("managed-key", reqwest::Method::GET).await {
                    Ok(meta) => {
                        let status = meta.get("status").and_then(Value::as_str).unwrap_or("");
                        let key_id = meta.get("key_id").and_then(Value::as_str).unwrap_or("");
                        let gen = meta.get("generation").and_then(Value::as_i64).unwrap_or(-1);
                        if status != "active" || key_id != k.key_id || gen != k.generation {
                            need_obtain = true;
                        }
                    }
                    Err(_) => {
                        need_obtain = true;
                    }
                }
            }
        }

        let managed_key = if need_obtain {
            let raw = self
                .authed_json("managed-key/credential", reqwest::Method::POST)
                .await?;
            let status = raw.get("status").and_then(Value::as_str).unwrap_or("");
            if status != "active" {
                return Err(anyhow!("TokenRhythm 托管密钥未启用 (status={status})"));
            }
            ManagedKey {
                secret: json_str(&raw, "secret")?,
                key_id: json_str(&raw, "key_id")?,
                generation: raw.get("generation").and_then(Value::as_i64).unwrap_or(1),
                account_id: raw
                    .get("account_id")
                    .and_then(Value::as_str)
                    .unwrap_or(&account_id)
                    .to_string(),
            }
        } else {
            existing_key.unwrap()
        };

        let view = {
            let mut g = self.inner.lock().await;
            g.saved.profile = Some(profile);
            if let Some(w) = wallet {
                g.saved.wallet = Some(w);
            }
            g.saved.managed_key = Some(managed_key);
            g.status = "signed_in".into();
            g.error = None;
            g.verified_at_ms = Utc::now().timestamp_millis();
            let _ = self.store.save_tokenrhythm_account(&g.saved);
            self.build_view(&g)
        };

        Ok(view)
    }

    pub async fn logout(&self) -> TokenRhythmAccountView {
        let old_tokens = {
            let mut g = self.inner.lock().await;
            if let Some(old) = g.attempt.take() {
                if let Some(tx) = old.shutdown_tx {
                    let _ = tx.send(());
                }
            }
            let tokens = g.saved.tokens.take();
            g.saved.managed_key = None;
            g.saved.profile = None;
            g.saved.wallet = None;
            g.status = "signed_out".into();
            g.error = None;
            g.verified_at_ms = 0;
            let _ = self.store.save_tokenrhythm_account(&g.saved);
            tokens
        };

        if let Some(tokens) = old_tokens {
            let mgr = self.clone();
            tokio::spawn(async move {
                let _ = mgr
                    .http
                    .delete(mgr.api_url("session"))
                    .bearer_auth(&tokens.access_token)
                    .timeout(Duration::from_secs(10))
                    .send()
                    .await;
            });
        }

        self.snapshot().await
    }

    async fn handle_auth_error(&self, err: &anyhow::Error) {
        let msg = err.to_string();
        let ended = msg.contains("ACCOUNT_SESSION_REVOKED")
            || msg.contains("ACCOUNT_SESSION_EXPIRED")
            || msg.contains("invalid_grant");
        let mut g = self.inner.lock().await;
        if ended {
            g.saved.tokens = None;
            g.saved.managed_key = None;
            g.saved.profile = None;
            g.saved.wallet = None;
            g.status = "reauth_required".into();
            g.error = Some("TokenRhythm 登录已过期，请重新点击一键登录".into());
            let _ = self.store.save_tokenrhythm_account(&g.saved);
        } else {
            g.error = Some(msg);
        }
    }

    async fn ensure_fresh_access_token(&self) -> Result<String> {
        let now_ms = Utc::now().timestamp_millis();
        let refresh_token = {
            let g = self.inner.lock().await;
            let Some(tokens) = g.saved.tokens.as_ref() else {
                return Err(anyhow!("ACCOUNT_LOGIN_REQUIRED"));
            };
            if tokens.expires_at_ms > now_ms + 30_000 {
                return Ok(tokens.access_token.clone());
            }
            tokens.refresh_token.clone()
        };

        let next = self
            .exchange_token(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh_token),
            ])
            .await?;
        let access = next.access_token.clone();
        let mut g = self.inner.lock().await;
        g.saved.tokens = Some(next);
        let _ = self.store.save_tokenrhythm_account(&g.saved);
        Ok(access)
    }

    async fn authed_json(&self, resource: &str, method: reqwest::Method) -> Result<Value> {
        let access = self.ensure_fresh_access_token().await?;
        let url = self.api_url(resource);
        let resp = self
            .http
            .request(method.clone(), &url)
            .bearer_auth(&access)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .with_context(|| format!("request failed: {url}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if status.is_success() {
            return unwrap_integration_envelope(&text, &url);
        }
        let code = extract_error_code(&text);
        if code.as_deref() == Some("ACCOUNT_TOKEN_EXPIRED")
            || status == reqwest::StatusCode::UNAUTHORIZED
        {
            // Force one refresh and retry
            let refresh_token = {
                let g = self.inner.lock().await;
                g.saved
                    .tokens
                    .as_ref()
                    .map(|t| t.refresh_token.clone())
                    .ok_or_else(|| anyhow!("ACCOUNT_LOGIN_REQUIRED"))?
            };
            let next = self
                .exchange_token(&[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", &refresh_token),
                ])
                .await?;
            let new_access = next.access_token.clone();
            {
                let mut g = self.inner.lock().await;
                g.saved.tokens = Some(next);
                let _ = self.store.save_tokenrhythm_account(&g.saved);
            }
            let retry = self
                .http
                .request(method, &url)
                .bearer_auth(&new_access)
                .timeout(Duration::from_secs(20))
                .send()
                .await
                .with_context(|| format!("retry failed: {url}"))?;
            let retry_status = retry.status();
            let retry_text = retry.text().await.unwrap_or_default();
            if retry_status.is_success() {
                return unwrap_integration_envelope(&retry_text, &url);
            }
            return Err(anyhow!(
                "TokenRhythm API HTTP {} ({}): {}",
                retry_status.as_u16(),
                extract_error_code(&retry_text).unwrap_or_default(),
                retry_text
            ));
        }

        Err(anyhow!(
            "TokenRhythm API HTTP {} ({}): {}",
            status.as_u16(),
            code.unwrap_or_default(),
            text
        ))
    }

    async fn exchange_token(&self, params: &[(&str, &str)]) -> Result<OAuthTokens> {
        let mut form: Vec<(&str, &str)> = Vec::with_capacity(params.len() + 1);
        form.push(("client_id", &self.client_id));
        form.extend_from_slice(params);

        let (dev_name, dev_os) = device_headers();
        let url = format!("{}/api/oauth/token", self.origin);
        let resp = self
            .http
            .post(&url)
            .header("X-TokenRhythm-Device-Name", dev_name)
            .header("X-TokenRhythm-Device-OS", dev_os)
            .form(&form)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .context("failed to contact TokenRhythm OAuth token endpoint")?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let code =
                extract_error_code(&text).unwrap_or_else(|| format!("HTTP_{}", status.as_u16()));
            return Err(anyhow!("TokenRhythm OAuth 换取令牌失败 ({code}): {text}"));
        }

        let raw: Value = serde_json::from_str(&text)
            .with_context(|| format!("invalid OAuth token response: {text}"))?;
        let expires_in = raw
            .get("expires_in")
            .and_then(Value::as_i64)
            .filter(|v| *v > 0 && *v <= 86_400)
            .ok_or_else(|| anyhow!("invalid expires_in in OAuth token response"))?;
        Ok(OAuthTokens {
            access_token: json_str(&raw, "access_token")?,
            refresh_token: json_str(&raw, "refresh_token")?,
            expires_at_ms: Utc::now().timestamp_millis() + expires_in * 1000,
            account_id: json_str(&raw, "account_id")?,
            session_id: json_str(&raw, "session_id")?,
        })
    }
}

#[derive(Clone)]
struct CallbackState {
    manager: TokenRhythmAccountManager,
    expected_state: String,
    gateway_base: String,
}

async fn oauth_callback_handler(
    State(cb): State<CallbackState>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let incoming_state = params.get("state").map(String::as_str).unwrap_or("");
    if !constant_time_eq(incoming_state, &cb.expected_state) {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Html("<h3>无效的 OAuth 回调状态（state 不匹配）</h3>"),
        )
            .into_response();
    }

    let code = params.get("code").cloned();
    let err = params.get("error").cloned();
    let status_param = if err.is_some() { "cancelled" } else { "ok" };
    cb.manager
        .handle_oauth_callback(code, err, incoming_state)
        .await;

    // 303 redirect to strip `code` and `state` from browser history / address bar
    Redirect::to(&format!("/oauth/done?status={status_param}")).into_response()
}

async fn oauth_done_handler(
    State(cb): State<CallbackState>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let ok = params.get("status").map(String::as_str) != Some("cancelled");
    let title = if ok {
        "TokenRhythm 账户已授权"
    } else {
        "TokenRhythm 授权已取消"
    };
    let subtitle = if ok {
        "RhythmRouter 正在后台自动获取托管密钥与模型列表，你可以关闭此标签页返回控制台。"
    } else {
        "你可以关闭此标签页，或随时在 RhythmRouter 中重新发起一键登录。"
    };
    let html = format!(
        r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<title>{title} · RhythmRouter</title>
<style>
  body {{ font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; background: #0f1115; color: #f3f4f6; display: flex; min-height: 100vh; align-items: center; justify-content: center; margin: 0; }}
  .card {{ max-width: 420px; width: 90%; background: #171a21; border: 1px solid #2b303b; border-radius: 14px; padding: 28px; text-align: center; box-shadow: 0 18px 40px rgba(0,0,0,.35); }}
  h1 {{ font-size: 18px; margin: 0 0 10px; }}
  p {{ font-size: 13px; color: #9ca3af; line-height: 1.6; margin: 0 0 20px; }}
  a {{ display: inline-block; padding: 9px 18px; border-radius: 8px; background: #f3f4f6; color: #111827; font-weight: 600; font-size: 13px; text-decoration: none; }}
</style>
</head>
<body>
  <div class="card">
    <h1>{title}</h1>
    <p>{subtitle}</p>
    <a href="{ret}">返回 RhythmRouter 控制台</a>
  </div>
  <script>setTimeout(function() {{ try {{ window.close(); }} catch (e) {{}} }}, 1800);</script>
</body>
</html>"#,
        ret = cb.gateway_base
    );
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Html(html),
    )
        .into_response()
}

fn device_headers() -> (&'static str, &'static str) {
    #[cfg(target_os = "windows")]
    {
        ("PC", "Windows 11")
    }
    #[cfg(target_os = "macos")]
    {
        ("Mac", "macOS 15")
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        ("Linux", "Linux")
    }
}

fn unwrap_integration_envelope(text: &str, url: &str) -> Result<Value> {
    if text.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    let val: Value =
        serde_json::from_str(text).with_context(|| format!("invalid JSON from {url}: {text}"))?;
    if let Some(code_val) = val.get("code") {
        if code_val.as_i64() != Some(0) {
            let msg = val.get("message").and_then(Value::as_str).unwrap_or(text);
            return Err(anyhow!("TokenRhythm API error (code={code_val}): {msg}"));
        }
        if let Some(data) = val.get("data") {
            return Ok(data.clone());
        }
    }
    Ok(val)
}

fn json_str(v: &Value, key: &str) -> Result<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| anyhow!("missing string field `{key}` in TokenRhythm response"))
}

fn extract_error_code(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    for key in ["code", "error", "error_code"] {
        if let Some(s) = v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return Some(s.to_string());
        }
    }
    if let Some(obj) = v.get("error").and_then(Value::as_object) {
        if let Some(s) = obj
            .get("code")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    None
}

fn parse_links(links_val: Option<&Value>, origin: &str) -> AccountLinks {
    let Some(obj) = links_val.and_then(Value::as_object) else {
        return AccountLinks::default();
    };
    let resolve = |k: &str| -> Option<String> {
        let raw = obj.get(k)?.as_str()?.trim();
        if raw.is_empty() {
            return None;
        }
        if raw.starts_with("https://") {
            Some(raw.to_string())
        } else if raw.starts_with('/') && !raw.starts_with("//") {
            Some(format!("{origin}{raw}"))
        } else {
            None
        }
    };
    AccountLinks {
        account: resolve("account"),
        usage: resolve("usage"),
        recharge: resolve("recharge"),
    }
}

fn parse_wallet(v: &Value) -> Option<AccountWallet> {
    let balances = v.get("balances")?.as_object()?;
    let str_field = |k: &str| {
        balances
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or("0")
            .to_string()
    };
    Some(AccountWallet {
        currency: v
            .get("currency")
            .and_then(Value::as_str)
            .unwrap_or("CNY")
            .to_string(),
        available: str_field("available"),
        recharge: str_field("recharge"),
        bonus: str_field("bonus"),
        as_of: v
            .get("as_of")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

pub fn mask_secret(secret: &str) -> String {
    let s = secret.trim();
    if s.len() <= 8 {
        return "••••".to_string();
    }
    let prefix: String = s.chars().take(4).collect();
    let suffix: String = s
        .chars()
        .rev()
        .take(4)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("{prefix}••••{suffix}")
}

pub fn random_token() -> String {
    let mut buf = [0u8; 32];
    buf[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    buf[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    base64url_no_pad(&buf)
}

pub fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64url_no_pad(&digest)
}

pub fn base64url_no_pad(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        }
    }
    out
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

pub fn build_authorize_url(
    origin: &str,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
    installation_id: &str,
) -> String {
    let params = [
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("state", state),
        ("code_challenge", code_challenge),
        ("code_challenge_method", "S256"),
        ("scope", OAUTH_SCOPES),
        ("installation_id", installation_id),
    ];
    let query = params
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    format!(
        "{}/api/oauth/authorize?{query}",
        origin.trim_end_matches('/')
    )
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_rfc7636_vector() {
        // RFC 7636 Appendix B official test vector
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_challenge(verifier), expected);
    }

    #[test]
    fn authorize_url_encodes_all_opensquilla_pkce_params() {
        let url = build_authorize_url(
            "https://tokenrhythm.studio",
            "opensquilla-desktop",
            "http://127.0.0.1:54321/oauth/callback",
            "state-abc",
            "chal-xyz",
            "inst-123",
        );
        assert!(url.starts_with("https://tokenrhythm.studio/api/oauth/authorize?"));
        assert!(url.contains("response_type=code"));
        assert!(url.contains("client_id=opensquilla-desktop"));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A54321%2Foauth%2Fcallback"));
        assert!(url.contains("code_challenge=chal-xyz"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("managed_key.obtain"));
        assert!(url.contains("installation_id=inst-123"));
    }

    #[test]
    fn masks_secret_cleanly() {
        assert_eq!(mask_secret("sk_live_1234567890abcd"), "sk_l••••abcd");
        assert_eq!(mask_secret("short"), "••••");
    }

    #[test]
    fn unwraps_tokenrhythm_data_envelope() {
        let wrapped = r#"{"code":0,"message":"ok","data":{"account_id":"acc_1","session_id":"sess_1","display_name":"Hank"}}"#;
        let inner = unwrap_integration_envelope(
            wrapped,
            "https://tokenrhythm.studio/api/v1/integrations/opensquilla/account",
        )
        .unwrap();
        assert_eq!(json_str(&inner, "account_id").unwrap(), "acc_1");
        assert_eq!(json_str(&inner, "session_id").unwrap(), "sess_1");

        let err_wrapped = r#"{"code":40101,"message":"token expired"}"#;
        assert!(
            unwrap_integration_envelope(err_wrapped, "https://tokenrhythm.studio/test").is_err()
        );
    }
}
