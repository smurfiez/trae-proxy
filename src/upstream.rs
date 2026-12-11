// Trae upstream client: IDE header set, model catalog (get_detail_param),
// chat (llm_raw_chat v2), entitlement usage probe.
//
// Header set follows the TraeCode IDE (desktop) contract verified against
// the live CN gateway: app/version-code pair, X-Ide-Function scoping,
// trace headers, and a stable per-account device fingerprint derived from
// the user id (the same shape other Trae relays use). Presenting the IDE's
// real machine ids on the modern chat endpoints trips upstream risk
// control (4011), while catalog/quota accept either set.

use crate::token::{Region, Session};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub model_name: String,
    pub function: String,
    pub config_source: i64,
    pub context: u64,
    pub output: u64,
    pub tools: bool,
    pub images: bool,
    pub credits: Option<String>,
    pub free: bool,
    pub efforts: Vec<String>,
}

fn app_id() -> String {
    std::env::var("TRAE_APP_ID")
        .unwrap_or_else(|_| "6eefa01c-1036-4c7e-9ca5-d891f63bfcd8".to_string())
}

fn ide_version(intl: bool) -> String {
    if let Ok(v) = std::env::var("TRAE_IDE_VERSION") {
        if !v.trim().is_empty() {
            return v;
        }
    }
    if intl { "3.6.2".to_string() } else { "3.4.30".to_string() }
}

fn version_code() -> String {
    // >= 20260901 unlocks the full catalog and the modern v2 chat binding;
    // older codes get a reduced function config (4001 on chat).
    std::env::var("TRAE_APP_VERSION_CODE").unwrap_or_else(|_| "20260901".to_string())
}

fn user_agent(intl: bool) -> String {
    if let Ok(v) = std::env::var("TRAE_USER_AGENT") {
        if !v.trim().is_empty() {
            return v;
        }
    }
    if intl { "Trae/3.6.2".to_string() } else { "Trae CN/3.4.3".to_string() }
}

fn sha256_hex(s: &str) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(s.as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// Stable per-account device fingerprint (derived from the user id, in the
/// same shape other Trae relays use): device id is the numeric user id,
/// machine id is a sha256 of "trae-machine:<uid>", brand picks from a fixed
/// list by uid hash. Same account always presents the same virtual machine.
fn device_fingerprint(uid: &str) -> (String, String, String) {
    let machine_id = sha256_hex(&format!("trae-machine:{uid}"));
    let device_id = if !uid.is_empty() && uid.chars().all(|c| c.is_ascii_digit()) {
        uid.to_string()
    } else {
        let hex = sha256_hex(&format!("trae-device:{uid}"));
        let n = u128::from_str_radix(&hex[..16], 16).unwrap_or(0);
        (1_000_000_000_000_000_000u128 + (n % 9_000_000_000_000_000_000u128)).to_string()
    };
    const BRANDS: [&str; 7] = ["92L3", "91C9", "814S", "8P15V", "35G4", "65G4", "55G4"];
    let h = sha256_hex(uid);
    let idx = (u8::from_str_radix(&h[..2], 16).unwrap_or(0) as usize) % BRANDS.len();
    (device_id, machine_id, BRANDS[idx].to_string())
}

/// The TraeCode IDE header set (verified on the live CN gateway for
/// catalog, quota, and v2 raw chat).
pub fn apply_headers(
    mut rb: reqwest::RequestBuilder,
    session: &Session,
    req_id: &str,
    function: &str,
    sse: bool,
) -> reqwest::RequestBuilder {
    let vc = version_code();
    let trace = uuid::Uuid::new_v4().simple().to_string();
    let span = &uuid::Uuid::new_v4().simple().to_string()[..16];
    let (device_id, machine_id, brand) = device_fingerprint(&session.user_id);
    rb = rb
        .header("Authorization", format!("Cloud-IDE-JWT {}", session.access_token))
        .header("X-Cloudide-Token", &session.access_token)
        .header("x-ide-token", &session.access_token)
        .header("x-uid", &session.user_id)
        .header("x-app-id", app_id())
        .header("x-app-version", "default")
        .header("x-app-version-code", &vc)
        .header("x-ide-version", ide_version(session.region_intl))
        .header("x-ide-version-code", &vc)
        .header("x-ide-version-type", "stable")
        .header("x-plugin-channel", "desktop")
        .header("X-App-Function", function)
        .header("X-Ide-Function", function)
        .header("x-request-id", req_id)
        .header("X-Custom-Trace-Id", &trace)
        .header("X-Flow-Traceparent", format!("04-{trace}-{span}-01"))
        .header("request-traffic-type", "prod")
        .header("x-device-cpu", "AMD")
        .header("x-device-brand", &brand)
        .header("x-device-type", "windows")
        .header("x-os-version", "Windows 10")
        .header("x-system-type", "Windows")
        .header("x-device-id", &device_id)
        .header("x-machine-id", &machine_id)
        .header("User-Agent", user_agent(session.region_intl))
        .header(
            "Accept",
            if sse { "text/event-stream" } else { "application/json" },
        );
    rb
}

pub fn effort_rank(e: &str) -> i32 {
    match e {
        "light" | "low" | "minimal" => 0,
        "high" | "medium" => 1,
        "extra_high" | "xhigh" | "max" => 2,
        _ => 3,
    }
}

fn parse_efforts(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a
            .iter()
            .filter_map(|x| {
                x.as_str()
                    .map(|s| s.to_string())
                    .or_else(|| x.get("name").and_then(|n| n.as_str()).map(|s| s.to_string()))
                    .or_else(|| x.get("level").and_then(|n| n.as_str()).map(|s| s.to_string()))
            })
            .collect(),
        Value::Bool(true) => vec!["light".into(), "high".into(), "extra_high".into()],
        Value::Object(o) => {
            // Live shape: {"default_level": "high", "options": ["light", ...],
            // "support_thinking": true}
            if let Some(opts) = o.get("options").and_then(|v| v.as_array()) {
                let mut out: Vec<String> = opts
                    .iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect();
                out.sort_by_key(|k| effort_rank(k));
                return out;
            }
            let skip = ["default_level", "default", "support_thinking"];
            let mut out: Vec<String> = o
                .keys()
                .filter(|k| !k.is_empty() && !skip.contains(&k.as_str()))
                .cloned()
                .collect();
            out.sort_by_key(|k| effort_rank(k));
            out
        }
        _ => Vec::new(),
    }
}

const EXCLUDED_PREFIXES: [&str; 6] = [
    "custom_",
    "search_agent",
    "browser_use",
    "computer_use",
    "file_search",
    "explore_",
];

fn entry_to_model(e: &Value, function: &str) -> Option<ModelInfo> {
    let config_name = e.get("config_name")?.as_str()?.to_string();
    // Auto-router configs: hidden from the IDE picker (is_invisible_to_user)
    // but callable. The solo_agent ones route fine (verified live); the
    // chat_v3 ones do not (doubao-for-auto's backend fails ModelLoading on
    // both scopes — excluded explicitly).
    let is_auto = config_name.ends_with("-auto");
    let solo_auto = is_auto && function == "solo_agent" && config_name != "doubao-for-auto";
    if config_name == "doubao-for-auto" {
        return None;
    }
    if e.get("is_invisible_to_user") == Some(&json!(true)) && !solo_auto {
        return None;
    }
    if e.get("config_switch") == Some(&json!(false)) {
        return None;
    }
    let dc = e.get("display_config").cloned().unwrap_or(Value::Null);
    let display_name = dc.get("display_name").and_then(|v| v.as_str()).unwrap_or("");
    // Internal/placeholder entries: no display name, advisor variants.
    if (display_name.is_empty() && !solo_auto)
        || config_name.contains("_advisor")
        || EXCLUDED_PREFIXES.iter().any(|p| config_name.starts_with(p))
    {
        return None;
    }
    let name = if solo_auto {
        if display_name.is_empty() {
            format!("Auto ({config_name})")
        } else {
            format!("{display_name} (Auto)")
        }
    } else {
        display_name.to_string()
    };
    // Usage field (when present) is the reliable chat-capability marker.
    if let Some(u) = e.get("usage").and_then(|v| v.as_str()) {
        if u != "chat_completion" {
            return None;
        }
    }
    let detail = e
        .get("model_detail_list")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or(Value::Null);
    let model_name = detail
        .get("model_name")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("{config_name}__dev"));
    let context = e
        .get("context_window_tokens")
        .and_then(|v| v.get("dev"))
        .and_then(|v| v.as_u64())
        .or_else(|| {
            let p = detail.get("prompt_max_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
            let m = detail.get("max_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
            if p + m > 0 { Some(p + m) } else { None }
        })
        .unwrap_or(128_000);
    let output = detail.get("max_tokens").and_then(|v| v.as_u64()).unwrap_or(8_192);
    let cost = detail.get("model_entitlement_usage_cost").cloned();
    let (credits, free) = match &cost {
        Some(Value::Number(n)) => {
            let free = n.as_f64().map(|f| f == 0.0).unwrap_or(false);
            (Some(format!("x{n} credits")), free)
        }
        _ => (None, false),
    };
    let custom_config = detail
        .get("custom_config")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let tools = !custom_config.contains("\"native_function_call\":false");
    let images = dc.get("multimodal") == Some(&json!(true));
    Some(ModelInfo {
        id: config_name,
        name,
        model_name,
        function: function.to_string(),
        config_source: e.get("config_source").and_then(|v| v.as_i64()).unwrap_or(1),
        context,
        output,
        tools,
        images,
        credits,
        free,
        efforts: parse_efforts(e.get("reasoning_effort_config").unwrap_or(&Value::Null)),
    })
}

/// Suffix duplicate display names so free/paid-style pairs stay tellable
/// apart (by credit multiplier when the group's credits differ, else by id).
fn disambiguate_names(mut models: Vec<ModelInfo>) -> Vec<ModelInfo> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut credits_by_name: HashMap<String, Vec<Option<String>>> = HashMap::new();
    for m in &models {
        *counts.entry(m.name.clone()).or_default() += 1;
        credits_by_name
            .entry(m.name.clone())
            .or_default()
            .push(m.credits.clone());
    }
    for m in &mut models {
        if counts.get(&m.name).copied().unwrap_or(0) > 1 {
            let group = credits_by_name.get(&m.name).cloned().unwrap_or_default();
            let differ = group.windows(2).any(|w| w[0] != w[1]);
            let suffix = if differ {
                m.credits.clone().filter(|c| !c.is_empty()).unwrap_or_else(|| m.id.clone())
            } else {
                m.id.clone()
            };
            m.name = format!("{} · {suffix}", m.name);
        }
    }
    models
}

fn extract_config_list(v: &Value) -> Vec<Value> {
    let node = v
        .get("config_info_list")
        .or_else(|| v.get("data").and_then(|d| d.get("config_info_list")))
        .or_else(|| v.get("Data").and_then(|d| d.get("config_info_list")));
    node.and_then(|n| n.as_array()).cloned().unwrap_or_default()
}

async fn fetch_function_catalog(
    http: &reqwest::Client,
    core: &str,
    session: &Session,
    function: &str,
) -> Vec<ModelInfo> {
    let req_id = uuid::Uuid::new_v4().to_string();
    let body = json!({
        "function": function,
        "config_names": null,
        "need_prompt": false,
        "current_config_info": null,
        "poly_prompt": true,
        "mode_type": null,
        "agent_type": null
    });
    let req = apply_headers(
        http.post(format!("{core}/api/ide/v1/get_detail_param")),
        session,
        &req_id,
        function,
        false,
    )
    .timeout(std::time::Duration::from_secs(20))
    .json(&body);
    match req.send().await {
        Ok(res) if res.status().is_success() => match res.json::<Value>().await {
            Ok(v) => extract_config_list(&v)
                .iter()
                .filter_map(|e| entry_to_model(e, function))
                .collect(),
            Err(e) => {
                eprintln!("[warn] catalog[{function}] parse failed: {e}");
                Vec::new()
            }
        },
        Ok(res) => {
            eprintln!("[warn] catalog[{function}] fetch status {}", res.status());
            Vec::new()
        }
        Err(e) => {
            eprintln!("[warn] catalog[{function}] fetch failed: {e}");
            Vec::new()
        }
    }
}

pub const AUTO_MODEL_ID: &str = "auto";

/// Synthetic catalog entry for the heuristic Auto router (see route_auto).
/// The IDE's own Auto (empty selection → gateway `doubao-for-auto`) is not
/// callable directly — its backend fails ModelLoading on direct calls — so
/// the proxy replicates the picker entry with local routing rules instead.
fn auto_model(peers: &[ModelInfo]) -> ModelInfo {
    ModelInfo {
        id: AUTO_MODEL_ID.to_string(),
        name: "Auto".to_string(),
        model_name: String::new(), // routing replaces this before any upstream call
        function: "chat_v3".to_string(),
        config_source: 1,
        context: peers.iter().map(|m| m.context).max().unwrap_or(128_000),
        output: peers.iter().map(|m| m.output).max().unwrap_or(8_192),
        tools: true,
        images: peers.iter().any(|m| m.images),
        credits: None,
        free: false,
        efforts: Vec::new(),
    }
}

fn fallback_model() -> ModelInfo {
    ModelInfo {
        id: "glm-5.3-flash".to_string(),
        name: "GLM-5.3-Flash".to_string(),
        model_name: "glm-5.3-flash__dev".to_string(),
        function: "chat_v3".to_string(),
        config_source: 1,
        context: 116_000,
        output: 8_192,
        tools: true,
        images: true,
        credits: None,
        free: false,
        efforts: Vec::new(),
    }
}

/// Fetch the merged catalog (solo_agent first, chat_v3 overwrites per
/// config_name) trying each core candidate host in order.
/// Returns (chosen_core_host, models).
pub async fn fetch_catalog(
    http: &reqwest::Client,
    cores: &[&str],
    session: &Session,
) -> (String, Vec<ModelInfo>) {
    for core in cores {
        let chat = fetch_function_catalog(http, core, session, "chat_v3").await;
        let solo = fetch_function_catalog(http, core, session, "solo_agent").await;
        if !chat.is_empty() || !solo.is_empty() {
            let mut by_id: BTreeMap<String, ModelInfo> = BTreeMap::new();
            for m in solo.into_iter().chain(chat.into_iter()) {
                by_id.insert(m.id.clone(), m);
            }
            let models: Vec<ModelInfo> = by_id.into_values().collect();
            let mut models = disambiguate_names(models);
            let auto = auto_model(&models);
            models.insert(0, auto);
            return (core.to_string(), models);
        }
        eprintln!("[warn] catalog empty from {core}, trying next host");
    }
    let core = cores.first().copied().unwrap_or("https://trae-api-cn.mchost.guru");
    eprintln!("[warn] catalog unavailable, falling back to glm-5.3-flash only");
    let fb = fallback_model();
    let auto = auto_model(std::slice::from_ref(&fb));
    (core.to_string(), vec![auto, fb])
}

pub async fn send_chat(
    http: &reqwest::Client,
    core: &str,
    session: &Session,
    body: &Value,
    function: &str,
    req_id: &str,
) -> Result<reqwest::Response, reqwest::Error> {
    let req = apply_headers(
        http.post(format!("{core}/api/ide/v2/llm_raw_chat")),
        session,
        req_id,
        function,
        true,
    )
    .json(body);
    req.send().await
}

fn request_has_images(client: &Value) -> bool {
    fn content_has_images(c: &Value) -> bool {
        match c {
            Value::Array(parts) => parts.iter().any(|p| {
                matches!(
                    p.get("type").and_then(|v| v.as_str()),
                    Some("image_url") | Some("input_image") | Some("image")
                )
            }),
            _ => false,
        }
    }
    client
        .get("messages")
        .and_then(|v| v.as_array())
        .map(|msgs| msgs.iter().any(|m| content_has_images(m.get("content").unwrap_or(&Value::Null))))
        .unwrap_or(false)
}

fn request_text_chars(client: &Value) -> usize {
    fn count(c: &Value) -> usize {
        match c {
            Value::String(s) => s.chars().count(),
            Value::Array(parts) => parts
                .iter()
                .map(|p| match p {
                    Value::String(s) => s.chars().count(),
                    _ => p.get("text").and_then(|v| v.as_str()).map(|s| s.chars().count()).unwrap_or(0),
                })
                .sum(),
            _ => 0,
        }
    }
    client
        .get("messages")
        .and_then(|v| v.as_array())
        .map(|msgs| msgs.iter().map(|m| count(m.get("content").unwrap_or(&Value::Null))).sum())
        .unwrap_or(0)
}

/// Heuristic Auto routing: pick a concrete catalog model for a request
/// sent to the virtual `auto` model. Rules (first match wins):
/// images → multimodal coding model; tools (agent use) → Trae's own
/// default model; very long input → largest context window; otherwise a
/// fast chat model. Preference lists degrade gracefully when a named
/// model is absent from a region's catalog.
pub fn route_auto(catalog: &[ModelInfo], client: &Value) -> Option<ModelInfo> {
    let concrete: Vec<&ModelInfo> = catalog.iter().filter(|m| m.id != AUTO_MODEL_ID).collect();
    let pick_named = |ids: &[&str]| -> Option<ModelInfo> {
        ids.iter()
            .find_map(|id| concrete.iter().find(|m| m.id == *id).map(|m| (*m).clone()))
    };
    if request_has_images(client) {
        if let Some(m) = pick_named(&["Doubao-Seed-Code", "glm-5.3-flash", "deepseek-v4.1-flash"]) {
            return Some(m);
        }
        if let Some(m) = concrete.iter().find(|m| m.images && m.tools) {
            return Some((*m).clone());
        }
        if let Some(m) = concrete.iter().find(|m| m.images) {
            return Some((*m).clone());
        }
    }
    let has_tools = client
        .get("tools")
        .and_then(|v| v.as_array())
        .map(|t| !t.is_empty())
        .unwrap_or(false);
    if has_tools {
        if let Some(m) = pick_named(&["Doubao-Seed-Code", "kimi-k3-auto", "glm-5.3-flash"]) {
            return Some(m);
        }
        if let Some(m) = concrete.iter().find(|m| m.tools) {
            return Some((*m).clone());
        }
    }
    if request_text_chars(client) > 100_000 {
        if let Some(m) = concrete.iter().max_by_key(|m| m.context) {
            return Some((*m).clone());
        }
    }
    if let Some(m) = pick_named(&["glm-5.3-flash", "deepseek-v4.1-flash", "Doubao-Seed-2.1-Turbo"]) {
        return Some(m);
    }
    concrete.first().map(|m| (*m).clone())
}

/// Entitlement usage probe for GET /v1/quota (full IDE header set; the pay
/// host differs per region — see Region::pay_candidates).
pub async fn fetch_quota(http: &reqwest::Client, reg: &Region, session: &Session) -> Option<Value> {
    let mut hosts: Vec<String> = Vec::new();
    for h in std::iter::once(session.account_host.clone()).chain(reg.pay_candidates.iter().map(|s| s.to_string())) {
        let h = h.trim_end_matches('/').to_string();
        if !hosts.contains(&h) {
            hosts.push(h);
        }
    }
    for host in hosts {
        let req_id = uuid::Uuid::new_v4().to_string();
        let req = apply_headers(
            http.get(format!("{host}/trae/api/v2/pay/ide_user_ent_usage")),
            session,
            &req_id,
            "chat_v3",
            false,
        )
        .timeout(std::time::Duration::from_secs(10));
        if let Ok(res) = req.send().await {
            if res.status().is_success() {
                if let Ok(v) = res.json::<Value>().await {
                    if v.get("total_balance").is_some() || v.get("balance_summary").is_some() {
                        return Some(v);
                    }
                }
            }
        }
        eprintln!("[warn] quota probe failed via {host}");
    }
    None
}
