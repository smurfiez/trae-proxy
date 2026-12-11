// trae-proxy: OpenAI-compatible endpoint over Trae's models.
//
// Talks to Trae's IDE agent backend (CN: https://trae-api-cn.mchost.guru,
// INTL: https://core-normal.traeapi.us) using the sign-in token from the
// local Trae apps - no separate API key. The backend speaks its own SSE
// protocol (llm_raw_chat v2); this proxy translates OpenAI <-> Trae both ways.
//
//   GET  /healthz                   -> {"ok":true}
//   GET  /v1/models                 -> live chat catalog (get_detail_param)
//   POST /v1/chat/completions       -> translated to llm_raw_chat (v2)
//   GET  /v1/quota                  -> entitlement usage probe (ide_user_ent_usage)
//
// Env:
//   PORT                    default 8793
//   HOST                    default 127.0.0.1 (loopback); set 0.0.0.0 for LAN
//   OPENAI_COMPAT_KEY       optional; if set, clients must send `Authorization: Bearer <key>`
//   MAX_CONCURRENT          default 3 - proxy self-throttle on in-flight backend calls
//   TRAE_PROXY_LOG          log file path (default trae-proxy.log in cwd)
//   TRAE_REGION             cn (default) or intl - which IDE login/realm to use
//   TRAE_ACCESS_TOKEN       override token instead of reading the IDE storage
//   TRAE_UPSTREAM_BASE      override core host (testing)
//   TRAE_APP_ID, TRAE_IDE_VERSION, TRAE_APP_VERSION_CODE  header overrides
//
// Stateless by design: each request forwards the client's full messages[].
// An X-Conversation-Id header is reused as the upstream session_id.

mod token;
mod translate;
mod upstream;

use axum::extract::State;
use axum::http::{header::AUTHORIZATION, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::{Stream, StreamExt};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::sync::Semaphore;
use translate::Translator;
use upstream::ModelInfo;

const FALLBACK_MODEL: &str = "glm-5.3-flash";

#[derive(Clone)]
struct AppState {
    http: reqwest::Client,
    core: Arc<String>,
    catalog: Arc<Vec<ModelInfo>>,
    sem: Arc<Semaphore>,
    key: Option<Arc<String>>,
    log_path: Arc<PathBuf>,
    region: token::Region,
}

/// Append a timestamped line to the log file and stdout.
fn log_line(state: &AppState, msg: &str) {
    let ts = humantime::format_rfc3339_seconds(std::time::SystemTime::now());
    let line = format!("[{ts}] {msg}");
    println!("{line}");
    if let Ok(mut f) =
        std::fs::OpenOptions::new().create(true).append(true).open(&*state.log_path)
    {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
}

fn snippet(bytes: &[u8], max: usize) -> String {
    let s = String::from_utf8_lossy(&bytes[..bytes.len().min(max)]);
    s.replace('\n', " \\n ")
}

// ---------------------------------------------------------------- handlers
fn auth_ok(state: &AppState, headers: &HeaderMap) -> bool {
    match &state.key {
        None => true,
        Some(expected) => headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == format!("Bearer {expected}")),
    }
}

fn err_response(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": {"message": message.into()}}))).into_response()
}

fn map_upstream_code(code: &str) -> StatusCode {
    match code {
        "4011" | "4008" => StatusCode::TOO_MANY_REQUESTS,
        "1005" => StatusCode::PAYMENT_REQUIRED,
        "4001" | "4023" => StatusCode::BAD_REQUEST,
        "4015" | "4019" | "401" => StatusCode::UNAUTHORIZED,
        "4028" => StatusCode::NOT_FOUND,
        _ => StatusCode::BAD_GATEWAY,
    }
}

fn coded_error(code: &str, message: &str) -> Response {
    let status = map_upstream_code(code);
    (
        status,
        Json(json!({"error": {"message": message, "type": "upstream_error", "code": code}})),
    )
        .into_response()
}

/// Map an upstream non-2xx JSON body ({code,message} envelopes) to an
/// OpenAI-style error, preserving a real HTTP 401 when present.
fn upstream_error(http_status: StatusCode, bytes: &[u8]) -> Response {
    let parsed = serde_json::from_slice::<Value>(bytes).ok();
    let (code, message) = match &parsed {
        Some(v) => {
            let code = v
                .get("code")
                .or_else(|| v.get("error").and_then(|e| e.get("code")))
                .map(|c| match c {
                    Value::Number(n) => n.to_string(),
                    Value::String(s) => s.clone(),
                    _ => String::new(),
                })
                .unwrap_or_default();
            let message = v
                .get("message")
                .or_else(|| v.get("msg"))
                .or_else(|| v.get("error").and_then(|e| e.get("message")))
                .and_then(|m| m.as_str())
                .unwrap_or("upstream error")
                .to_string();
            (code, message)
        }
        None => (String::new(), snippet(bytes, 300)),
    };
    let status = if http_status == StatusCode::UNAUTHORIZED {
        StatusCode::UNAUTHORIZED
    } else {
        map_upstream_code(&code)
    };
    (
        status,
        Json(json!({"error": {"message": message, "type": "upstream_error", "code": code}})),
    )
        .into_response()
}

async fn healthz() -> Response {
    Json(json!({"ok": true})).into_response()
}

async fn models(State(state): State<AppState>, headers: HeaderMap) -> Response {
    log_line(&state, "GET /v1/models");
    if !auth_ok(&state, &headers) {
        return err_response(StatusCode::UNAUTHORIZED, "bad bearer token");
    }
    Json(json!({
        "object": "list",
        "data": state.catalog.iter().map(|m| {
            let mut o = json!({
                "id": m.id, "object": "model", "owned_by": "trae",
                "name": m.name, "context_length": m.context,
                "max_output_tokens": m.output, "tools": m.tools, "images": m.images,
                "free": m.free
            });
            if let Some(c) = &m.credits {
                if !c.is_empty() {
                    o["credits"] = json!(c);
                }
            }
            o
        }).collect::<Vec<_>>()
    }))
    .into_response()
}

async fn quota(State(state): State<AppState>, headers: HeaderMap) -> Response {
    log_line(&state, "GET /v1/quota");
    if !auth_ok(&state, &headers) {
        return err_response(StatusCode::UNAUTHORIZED, "bad bearer token");
    }
    let Some(sess) = token::session(&state.region, false) else {
        return err_response(
            StatusCode::UNAUTHORIZED,
            "no Trae login token found - open Trae and sign in (or set TRAE_ACCESS_TOKEN)",
        );
    };
    let usage = upstream::fetch_quota(&state.http, &state.region, &sess).await;
    let quota_obj = usage.as_ref().map(|v| {
        let remaining = v
            .get("credit_category_summaries")
            .and_then(|a| a.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("remaining_credits"))
            .cloned();
        json!({
            "total_balance": v.get("total_balance").cloned().unwrap_or(Value::Null),
            "total_quota": v.get("total_quota").cloned().unwrap_or(Value::Null),
            "consumed_amount": v.get("usage_summary").and_then(|u| u.get("consumed_amount")).cloned().unwrap_or(Value::Null),
            "consumption_ratio": v.get("usage_summary").and_then(|u| u.get("consumption_ratio")).cloned().unwrap_or(Value::Null),
            "remaining_credits": remaining,
            "is_credits_billing": v.get("is_credits_billing").cloned().unwrap_or(Value::Null),
            "is_pay_freshman": v.get("is_pay_freshman").cloned().unwrap_or(Value::Null),
            "trial_status": v.get("trial_status").cloned().unwrap_or(Value::Null),
        })
    });
    Json(json!({
        "region": if state.region.intl { "intl" } else { "cn" },
        "upstream": (*state.core).clone(),
        "quota": quota_obj.unwrap_or(Value::Null),
    }))
    .into_response()
}

fn drain_lines(leftover: &mut String, translator: &mut Translator, queue: &mut VecDeque<axum::body::Bytes>) {
    while let Some(pos) = leftover.find('\n') {
        let line: String = leftover.drain(..=pos).collect();
        let text = translator.feed_line(&line);
        if !text.is_empty() {
            queue.push_back(axum::body::Bytes::from(text));
        }
    }
}

struct TranslateState {
    upstream: Pin<Box<dyn Stream<Item = Result<axum::body::Bytes, reqwest::Error>> + Send>>,
    translator: Translator,
    leftover: String,
    queue: VecDeque<axum::body::Bytes>,
    input_done: bool,
}

async fn chat(State(state): State<AppState>, headers: HeaderMap, body: Json<Value>) -> Response {
    if !auth_ok(&state, &headers) {
        return err_response(StatusCode::UNAUTHORIZED, "bad bearer token");
    }
    let Some(mut sess) = token::session(&state.region, false) else {
        return err_response(
            StatusCode::UNAUTHORIZED,
            "no Trae login token found - open Trae and sign in (or set TRAE_ACCESS_TOKEN)",
        );
    };
    let messages = body.0.get("messages").cloned().unwrap_or(Value::Null);
    if !messages.is_array() {
        return err_response(StatusCode::BAD_REQUEST, "messages[] required");
    }
    let stream = body.0.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
    let include_usage = body
        .0
        .get("stream_options")
        .and_then(|v| v.get("include_usage"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let msg_count = body.0.get("messages").and_then(|m| m.as_array()).map(|a| a.len()).unwrap_or(0);
    let tool_count = body.0.get("tools").and_then(|m| m.as_array()).map(|a| a.len()).unwrap_or(0);
    log_line(
        &state,
        &format!(
            "POST /v1/chat/completions model={} stream={stream} msgs={msg_count} tools={tool_count}",
            body.0.get("model").and_then(|m| m.as_str()).unwrap_or("(default)")
        ),
    );

    let requested = body.0.get("model").and_then(|m| m.as_str()).unwrap_or("");
    let wanted_id = requested.rsplit('/').next().unwrap_or("").to_string();
    let wanted_id = if wanted_id.is_empty() {
        state
            .catalog
            .iter()
            .find(|m| m.id == FALLBACK_MODEL)
            .or_else(|| state.catalog.first())
            .map(|m| m.id.clone())
            .unwrap_or_default()
    } else {
        wanted_id
    };
    let Some(mut model) = state.catalog.iter().find(|m| m.id == wanted_id).cloned() else {
        return err_response(
            StatusCode::BAD_REQUEST,
            format!(
                "unknown model '{}'. Available models: {}",
                requested,
                state.catalog.iter().map(|m| m.id.as_str()).collect::<Vec<_>>().join(", ")
            ),
        );
    };

    if model.id == upstream::AUTO_MODEL_ID {
        match upstream::route_auto(&state.catalog, &body.0) {
            Some(picked) => {
                log_line(&state, &format!("auto routed to {}", picked.id));
                model = picked;
            }
            None => {
                return err_response(StatusCode::BAD_GATEWAY, "auto router: no concrete model available");
            }
        }
    }

    let _permit = match state.sem.try_acquire() {
        Ok(p) => p,
        Err(_) => {
            return err_response(
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "proxy busy: max {} concurrent backend call(s)",
                    state.sem.available_permits() + 1
                ),
            )
        }
    };

    let session_id = headers
        .get("x-conversation-id")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let req_id = uuid::Uuid::new_v4().to_string();
    let upstream_body = translate::build_upstream_body(&body.0, &model, &session_id);

    let mut res = upstream::send_chat(&state.http, &state.core, &sess, &upstream_body, &model.function, &req_id).await;
    if let Ok(up) = &res {
        if up.status() == StatusCode::UNAUTHORIZED {
            if let Some(s2) = token::refresh(&state.http, &state.region).await {
                if s2.access_token != sess.access_token {
                    log_line(&state, "upstream 401: refreshed Trae token, retrying once");
                    sess = s2;
                    res = upstream::send_chat(&state.http, &state.core, &sess, &upstream_body, &model.function, &req_id).await;
                }
            }
        }
    }

    let up = match res {
        Err(e) => {
            log_line(&state, &format!("upstream ERROR: {e}"));
            return err_response(StatusCode::BAD_GATEWAY, format!("backend request failed: {e}"));
        }
        Ok(up) => up,
    };
    let status = StatusCode::from_u16(up.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    if !status.is_success() {
        let bytes = up.bytes().await.unwrap_or_default();
        log_line(
            &state,
            &format!(
                "upstream {status} model={} req={req_id}: {}",
                model.id,
                snippet(&bytes, 400)
            ),
        );
        return upstream_error(status, &bytes);
    }

    if stream {
        // Peek at the first translated output before committing to a 200:
        // Trae reports many failures as SSE error events inside a 200 stream.
        let mut upstream_stream = up.bytes_stream();
        let mut translator = Translator::new(model.id.clone(), include_usage);
        let mut leftover = String::new();
        let mut queue: VecDeque<axum::body::Bytes> = VecDeque::new();
        let mut input_done = false;
        while queue.is_empty() && !input_done {
            match upstream_stream.next().await {
                Some(Ok(chunk)) => {
                    leftover.push_str(&String::from_utf8_lossy(&chunk));
                    drain_lines(&mut leftover, &mut translator, &mut queue);
                    if let Some((code, message)) = translator.error().cloned() {
                        if !translator.emitted() && queue.is_empty() {
                            log_line(&state, &format!("upstream error {code}: {message}"));
                            drop(_permit);
                            return coded_error(&code, &message);
                        }
                    }
                }
                Some(Err(e)) => {
                    if !translator.emitted() && queue.is_empty() {
                        return err_response(
                            StatusCode::BAD_GATEWAY,
                            format!("backend request failed: {e}"),
                        );
                    }
                    input_done = true;
                }
                None => input_done = true,
            }
        }
        if let Some((code, message)) = translator.error().cloned() {
            if !translator.emitted() && queue.is_empty() {
                return coded_error(&code, &message);
            }
        }
        let state_stream = TranslateState {
            upstream: Box::pin(upstream_stream),
            translator,
            leftover,
            queue,
            input_done,
        };
        let unfolded = futures::stream::unfold(state_stream, |mut st| async move {
            loop {
                if let Some(b) = st.queue.pop_front() {
                    return Some((Ok::<axum::body::Bytes, std::io::Error>(b), st));
                }
                if st.input_done {
                    return None;
                }
                match st.upstream.next().await {
                    Some(Ok(chunk)) => {
                        st.leftover.push_str(&String::from_utf8_lossy(&chunk));
                        drain_lines(&mut st.leftover, &mut st.translator, &mut st.queue);
                    }
                    Some(Err(_)) | None => {
                        st.input_done = true;
                        // Flush any partial last line, then finish + [DONE].
                        if !st.leftover.is_empty() {
                            let line = std::mem::take(&mut st.leftover);
                            let text = st.translator.feed_line(&line);
                            if !text.is_empty() {
                                st.queue.push_back(axum::body::Bytes::from(text));
                            }
                        }
                        let tail = st.translator.finish();
                        if !tail.is_empty() {
                            st.queue.push_back(axum::body::Bytes::from(tail));
                        }
                        st.queue.push_back(axum::body::Bytes::from("data: [DONE]\\n\\n"));
                    }
                }
            }
        });
        let tee = LogStream {
            inner: Box::pin(unfolded),
            buf: Vec::new(),
            total: 0,
            state: state.clone(),
            label: format!("stream {status} model={} req={req_id}", model.id),
        };
        Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/event-stream")
            .header("cache-control", "no-cache")
            .body(axum::body::Body::from_stream(tee))
            .unwrap()
    } else {
        let bytes = up.bytes().await.unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        let mut translator = Translator::new(model.id.clone(), true);
        let mut translated = String::new();
        for line in text.lines() {
            translated.push_str(&translator.feed_line(line));
        }
        if let Some((code, message)) = translator.error().cloned() {
            if !translator.emitted() {
                log_line(&state, &format!("upstream error {code}: {message}"));
                return coded_error(&code, &message);
            }
        }
        translated.push_str(&translator.finish());
        let completion = translate::collect_completion(&translated);
        let reply = completion["choices"][0]["message"]["content"]
            .as_str()
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| match completion["choices"][0]["message"]["tool_calls"].as_array() {
                Some(tcs) if !tcs.is_empty() => format!(
                    "<tool_calls: {}>",
                    tcs.iter()
                        .filter_map(|t| t["function"]["name"].as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                _ => String::new(),
            });
        log_line(
            &state,
            &format!(
                "reply {status} model={} req={req_id}: {}",
                model.id,
                snippet(reply.as_bytes(), 300)
            ),
        );
        Json(completion).into_response()
    }
}

/// Stream wrapper: passes bytes through untouched, logs the first 1 KiB and
/// the total size when the stream ends.
struct LogStream<S> {
    inner: S,
    buf: Vec<u8>,
    total: usize,
    state: AppState,
    label: String,
}

impl<S> Stream for LogStream<S>
where
    S: Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Unpin,
{
    type Item = Result<axum::body::Bytes, std::io::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match Pin::new(&mut self.inner).poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                self.total += chunk.len();
                if self.buf.len() < 1024 {
                    let take = (1024 - self.buf.len()).min(chunk.len());
                    self.buf.extend_from_slice(&chunk[..take]);
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(e))) => {
                log_line(&self.state, &format!("{}: stream ERROR: {e}", self.label));
                Poll::Ready(Some(Err(e)))
            }
            Poll::Ready(None) => {
                log_line(
                    &self.state,
                    &format!(
                        "{}: done total={}B first-bytes: {}",
                        self.label,
                        self.total,
                        snippet(&self.buf, 300)
                    ),
                );
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

// ---------------------------------------------------------------- main
#[tokio::main]
async fn main() {
    let host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8793);
    let max_conc: usize = std::env::var("MAX_CONCURRENT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(3);
    let log_path = std::env::var("TRAE_PROXY_LOG")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("trae-proxy.log"));
    let region = token::region();

    let Some(startup_session) = token::session(&region, true) else {
        eprintln!("No Trae login token found. Open Trae{} once and sign in,", if region.intl { " (international)" } else { " CN" });
        eprintln!("or set TRAE_ACCESS_TOKEN=<access token> (TRAE_REGION=intl for the international app).");
        std::process::exit(1);
    };

    let cores: Vec<&str> = match std::env::var("TRAE_UPSTREAM_BASE") {
        Ok(v) if !v.trim().is_empty() => vec![Box::leak(v.trim_end_matches('/').to_string().into_boxed_str())],
        _ => region.core_candidates.to_vec(),
    };
    let http = reqwest::Client::new();
    let (core, catalog) = upstream::fetch_catalog(&http, &cores, &startup_session).await;
    println!(
        "[catalog] {} chat model(s) via {core}: {}",
        catalog.len(),
        catalog.iter().map(|m| m.id.as_str()).collect::<Vec<_>>().join(", ")
    );

    let state = AppState {
        http,
        core: Arc::new(core.clone()),
        catalog: Arc::new(catalog),
        sem: Arc::new(Semaphore::new(max_conc)),
        key: std::env::var("OPENAI_COMPAT_KEY").ok().map(Arc::from),
        log_path: Arc::new(log_path.clone()),
        region: region.clone(),
    };
    println!("[log] writing to {}", log_path.display());

    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/models", get(models))
        .route("/v1/quota", get(quota))
        .route("/v1/chat/completions", post(chat))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind((host.as_str(), port)).await.unwrap();
    let lan = if host == "0.0.0.0" { local_ip_hint() } else { None };
    let mut urls = format!("http://127.0.0.1:{port}/v1");
    if let Some(ip) = lan {
        urls = format!("{urls} and http://{ip}:{port}/v1");
    }
    println!(
        "trae-proxy: Trae ({}) on {urls} via {core} (auth {})",
        if region.intl { "intl" } else { "cn" },
        if state.key.is_some() { "on" } else { "OFF" }
    );
    if host != "127.0.0.1" && state.key.is_none() {
        eprintln!("[warn] listening on the LAN with NO auth - anyone on this network can spend your Trae credits.");
        eprintln!("       set OPENAI_COMPAT_KEY=<secret> and have clients send: Authorization: Bearer <secret>");
    }
    axum::serve(listener, app).await.unwrap();
}

/// First site-local IPv4 address, for the startup banner (best effort).
fn local_ip_hint() -> Option<String> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.168.0.1:1").ok()?;
    s.local_addr().ok().map(|a| a.ip().to_string())
}
