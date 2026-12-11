// OpenAI <-> Trae llm_raw_chat (v2) translation.
//
// Request: OpenAI messages/tools become Trae's structured parts body
// (content arrays, tools[].function.parameters as a JSON *string*, model as
// config_name + __dev model_name, function scope via X-Ide-Function header
// and the model's catalog function).
// Response: Trae SSE events (output/message/text with incremental
// content/response + reasoning, tool_calls with function_call fragments,
// token_usage, done, error) become OpenAI chat.completion.chunk SSE.

use crate::upstream::{effort_rank, ModelInfo};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Upstream mistakes OpenCode's native tool tags for its own tool protocol
/// and aborts output mid-stream; rewrite them to neutral tags in history.
fn sanitize_tool_tags(text: &str) -> String {
    text.replace("</opencode_tool_call>", "</tool_invoke>")
        .replace("<opencode_tool_call>", "<tool_invoke>")
        .replace("</opencode_tool_result>", "</tool_result>")
        .replace("<opencode_tool_result", "<tool_result")
}

fn convert_content(content: &Value) -> Value {
    match content {
        Value::String(s) => json!([{"type": "text", "text": sanitize_tool_tags(s)}]),
        Value::Array(parts) => {
            let mut out: Vec<Value> = Vec::new();
            for p in parts {
                match p.get("type").and_then(|v| v.as_str()) {
                    Some("text") => {
                        let t = p.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        out.push(json!({"type": "text", "text": sanitize_tool_tags(t)}));
                    }
                    Some("image_url") => {
                        let url = p
                            .get("image_url")
                            .and_then(|v| v.get("url"))
                            .and_then(|v| v.as_str())
                            .or_else(|| p.get("image_url").and_then(|v| v.as_str()))
                            .unwrap_or("");
                        out.push(json!({"type": "image_url", "image_url": {"url": url}}));
                    }
                    _ => {
                        if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                            out.push(json!({"type": "text", "text": sanitize_tool_tags(t)}));
                        }
                    }
                }
            }
            if out.is_empty() {
                out.push(json!({"type": "text", "text": ""}));
            }
            Value::Array(out)
        }
        _ => json!([{"type": "text", "text": ""}]),
    }
}

fn convert_message(m: &Value) -> Value {
    let raw_role = m.get("role").and_then(|v| v.as_str()).unwrap_or("user");
    let role = match raw_role {
        "developer" => "system",
        "function" => "tool",
        other => other,
    };
    let mut out = json!({
        "role": role,
        "content": convert_content(m.get("content").unwrap_or(&Value::Null)),
    });
    if let Some(name) = m.get("name").and_then(|v| v.as_str()) {
        out["name"] = json!(name);
    }
    if let Some(tcid) = m.get("tool_call_id").and_then(|v| v.as_str()) {
        out["tool_call_id"] = json!(tcid);
    }
    if let Some(tcs) = m.get("tool_calls").and_then(|v| v.as_array()) {
        let converted: Vec<Value> = tcs
            .iter()
            .map(|tc| {
                let f = tc.get("function").cloned().unwrap_or(Value::Null);
                let args = match f.get("arguments") {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                    None => String::new(),
                };
                json!({
                    "id": tc.get("id").cloned().unwrap_or(Value::Null),
                    "type": "function",
                    "function_call": {
                        "name": f.get("name").cloned().unwrap_or(Value::Null),
                        "arguments": args,
                    }
                })
            })
            .collect();
        out["tool_calls"] = Value::Array(converted);
    }
    out
}

fn map_effort(requested: &str, supported: &[String]) -> Option<String> {
    if supported.is_empty() {
        return None;
    }
    let want = effort_rank(requested);
    // Highest supported effort whose rank <= requested rank; else the lowest.
    let mut best: Option<&String> = None;
    for e in supported {
        if effort_rank(e) <= want {
            match best {
                Some(b) if effort_rank(b) >= effort_rank(e) => {}
                _ => best = Some(e),
            }
        }
    }
    if let Some(b) = best {
        return Some(b.clone());
    }
    supported
        .iter()
        .min_by_key(|e| effort_rank(e))
        .cloned()
}

/// Raw-v2 accepts only a string tool_choice: "none"/"auto"/"required" or a
/// bare function name. OpenAI object forms are normalized here (an object
/// otherwise makes the gateway reject the request with HTTP 400).
fn normalize_tool_choice(tc: Option<&Value>) -> Option<String> {
    match tc {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(if *b { "auto" } else { "none" }.to_string()),
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.is_empty() { None } else { Some(s.to_string()) }
        }
        Some(Value::Object(o)) => {
            let ty = o.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if ["none", "auto", "required"].contains(&ty) {
                return Some(ty.to_string());
            }
            let name = o
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|v| v.as_str())
                .or_else(|| o.get("name").and_then(|v| v.as_str()));
            match name {
                Some(n) if !n.is_empty() => Some(n.to_string()),
                _ if ty == "function" || ty == "tool" => Some("auto".to_string()),
                _ => None,
            }
        }
        Some(_) => None,
    }
}

pub fn build_upstream_body(
    client: &Value,
    model: &ModelInfo,
    function_scope: &str,
    session_id: &str,
) -> Value {
    let messages: Vec<Value> = client
        .get("messages")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(convert_message).collect())
        .unwrap_or_default();
    // Concrete models: v2 raw-chat body (TraeCode IDE contract) — function
    // scope travels in the X-Ide-Function header, and the same id binds
    // conversation_id + session_id.
    // Auto: llm_utils_chat lane with empty config fields +
    // model_selection_strategy:"auto" — the gateway resolves the model
    // server-side, exactly as the IDE harness sends it.
    let mut body = if model.utils_auto {
        json!({
            "messages": messages,
            "function": function_scope,
            "stream": true,
            "config_name": "",
            "model": "",
            "model_name": "",
            "config_source": 1,
            "is_custom_model": false,
            "provider": "",
            "session_id": session_id,
            "model_selection_strategy": "auto",
        })
    } else {
        json!({
            "messages": messages,
            "stream": true,
            "config_name": model.id,
            "model_name": model.model_name,
            "config_source": model.config_source,
            "conversation_id": session_id,
            "session_id": session_id,
        })
    };
    if let Some(tools) = client.get("tools").and_then(|v| v.as_array()) {
        let converted: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let f = t.get("function").cloned().unwrap_or(Value::Null);
                let name = f.get("name").and_then(|v| v.as_str())?;
                let params = f
                    .get("parameters")
                    .map(|p| match p {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_else(|| "{}".to_string());
                let description = f
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                Some(json!({
                    "type": "function",
                    "function": {
                        "name": name,
                        "description": description,
                        "parameters": params,
                    }
                }))
            })
            .collect();
        body["tools"] = Value::Array(converted);
    }
    if let Some(choice) = normalize_tool_choice(client.get("tool_choice")) {
        body["tool_choice"] = json!(choice);
    }
    // Auto resolves its model (and effort support) server-side; sending an
    // effort for a gateway-picked model risks a 4001, so skip it there.
    if !model.utils_auto {
        if let Some(eff) = client.get("reasoning_effort").and_then(|v| v.as_str()) {
            if let Some(mapped) = map_effort(eff, &model.efforts) {
                body["reasoning_effort"] = json!(mapped);
            }
        }
    }
    body
}

#[derive(Default)]
struct ToolAcc {
    id: String,
    name: String,
    args: String,
    started: bool,
}

pub struct Translator {
    model_id: String,
    include_usage: bool,
    resp_id: String,
    created: i64,
    started: bool,
    finished: bool,
    emitted: bool,
    cur_event: String,
    tools: BTreeMap<usize, ToolAcc>,
    usage: Option<Value>,
    finish_reason: Option<String>,
    error: Option<(String, String)>,
}

impl Translator {
    pub fn new(model_id: String, include_usage: bool) -> Self {
        Self {
            model_id,
            include_usage,
            resp_id: format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()),
            created: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
            started: false,
            finished: false,
            emitted: false,
            cur_event: String::new(),
            tools: BTreeMap::new(),
            usage: None,
            finish_reason: None,
            error: None,
        }
    }

    pub fn error(&self) -> Option<&(String, String)> {
        self.error.as_ref()
    }

    pub fn emitted(&self) -> bool {
        self.emitted
    }

    fn chunk(&mut self, delta: Value, finish: Option<&str>) -> String {
        self.emitted = true;
        let fr = match finish {
            Some(f) => json!(f),
            None => Value::Null,
        };
        let payload = json!({
            "id": self.resp_id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model_id,
            "choices": [{"index": 0, "delta": delta, "finish_reason": fr}],
        });
        format!("data: {payload}\n\n")
    }

    fn ensure_started(&mut self, out: &mut String) {
        if !self.started {
            self.started = true;
            out.push_str(&self.chunk(json!({"role": "assistant", "content": ""}), None));
        }
    }

    fn record_usage(&mut self, data: &Value) {
        let get = |k: &str| data.get(k).cloned().filter(|v| !v.is_null());
        let mut u = json!({});
        if let Some(v) = get("prompt_tokens") { u["prompt_tokens"] = v; }
        if let Some(v) = get("completion_tokens") { u["completion_tokens"] = v; }
        if let Some(v) = get("total_tokens") { u["total_tokens"] = v; }
        if let Some(v) = get("cache_read_input_tokens") {
            u["prompt_tokens_details"] = json!({"cached_tokens": v});
        }
        if let Some(v) = get("reasoning_tokens") {
            u["completion_tokens_details"] = json!({"reasoning_tokens": v});
        }
        if u.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
            self.usage = Some(u);
        }
    }

    /// Feed one SSE line; returns translated SSE text (possibly empty).
    pub fn feed_line(&mut self, line: &str) -> String {
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some(ev) = line.strip_prefix("event:") {
            self.cur_event = ev.trim().to_string();
            return String::new();
        }
        let Some(data_str) = line.strip_prefix("data:") else { return String::new() };
        let data_str = data_str.trim();
        if data_str == "[DONE]" {
            return String::new();
        }
        let Ok(data) = serde_json::from_str::<Value>(data_str) else { return String::new() };
        let ev = self.cur_event.clone();
        let mut out = String::new();

        if ev == "error" || data.get("error").is_some_and(|e| e.is_object()) {
            let (code, message) = match data.get("error").filter(|e| e.is_object()) {
                Some(e) => (
                    e.get("code").map(|c| match c { Value::Number(n) => n.to_string(), Value::String(s) => s.clone(), _ => String::new() }).unwrap_or_default(),
                    e.get("message").and_then(|m| m.as_str()).unwrap_or("upstream error").to_string(),
                ),
                None => (
                    data.get("code").map(|c| match c { Value::Number(n) => n.to_string(), Value::String(s) => s.clone(), _ => String::new() }).unwrap_or_default(),
                    data.get("message").and_then(|m| m.as_str()).unwrap_or("upstream error").to_string(),
                ),
            };
            self.error = Some((code.clone(), message.clone()));
            if self.emitted {
                let payload = json!({"error": {"message": message, "type": "upstream_error", "code": code}});
                out.push_str(&format!("data: {payload}\n\n"));
            }
            return out;
        }

        if ev == "token_usage" || ev == "usage" || ev == "notify_usage" || data.get("prompt_tokens").is_some() {
            self.record_usage(&data);
            return out;
        }

        if ev == "done" {
            if let Some(f) = data.get("finish_reason").and_then(|v| v.as_str()) {
                if !f.is_empty() {
                    self.finish_reason = Some(f.to_string());
                }
            }
            return out;
        }

        // Ignored event classes.
        if matches!(ev.as_str(), "metadata" | "progress_notice" | "queue_begin" | "queue_end" | "request_wait_in_queue" | "timing_cost" | "extra_info") {
            return out;
        }

        // Content / reasoning increments (output | message | text | unknown with fields).
        let content = data
            .get("content")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| data.get("response").and_then(|v| v.as_str()).filter(|s| !s.is_empty()));
        let reasoning = data
            .get("reasoning_content")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| data.get("reasoning").and_then(|v| v.as_str()).filter(|s| !s.is_empty()));
        if content.is_some() || reasoning.is_some() {
            self.ensure_started(&mut out);
            let delta = json!({
                "content": content.unwrap_or(""),
                "reasoning_content": reasoning.unwrap_or(""),
            });
            out.push_str(&self.chunk(delta, None));
        }

        // Tool-call fragments.
        if let Some(tcs) = data.get("tool_calls").and_then(|v| v.as_array()) {
            for (pos, tc) in tcs.iter().enumerate() {
                let idx = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(pos as u64) as usize;
                let fc = tc.get("function_call").or_else(|| tc.get("function")).cloned().unwrap_or(Value::Null);
                // partial_arguments is this frame's increment; arguments may be
                // an increment or a cumulative snapshot (prefix ⇒ replace).
                let frag = {
                    let acc = self.tools.entry(idx).or_default();
                    if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                        if !id.is_empty() { acc.id = id.to_string(); }
                    }
                    if let Some(nm) = fc.get("name").and_then(|v| v.as_str()) {
                        if !nm.is_empty() && acc.name.is_empty() { acc.name = nm.to_string(); }
                    }
                    let (candidate, is_partial) = match fc.get("partial_arguments").and_then(|v| v.as_str()) {
                        Some(p) => (p.to_string(), true),
                        None => (fc.get("arguments").and_then(|v| v.as_str()).unwrap_or("").to_string(), false),
                    };
                    let delta_args = if is_partial || candidate.is_empty() {
                        acc.args.push_str(&candidate);
                        candidate.clone()
                    } else if candidate.starts_with(&acc.args) {
                        let d = candidate[acc.args.len()..].to_string();
                        acc.args = candidate.clone();
                        d
                    } else {
                        acc.args.push_str(&candidate);
                        candidate.clone()
                    };
                    let first = !acc.started;
                    acc.started = true;
                    (acc.id.clone(), acc.name.clone(), delta_args, first)
                };
                self.ensure_started(&mut out);
                let (tid, tname, delta_args, first) = frag;
                let mut item = json!({"index": idx, "function": {"arguments": delta_args}});
                if first {
                    item["id"] = json!(tid);
                    item["type"] = json!("function");
                    item["function"]["name"] = json!(tname);
                }
                out.push_str(&self.chunk(json!({"tool_calls": [item]}), None));
            }
        }
        out
    }

    /// Final translation tail: finish chunk (+ usage chunk when requested).
    /// The caller appends `data: [DONE]`.
    pub fn finish(&mut self) -> String {
        if self.finished {
            return String::new();
        }
        self.finished = true;
        let mut out = String::new();
        self.ensure_started(&mut out);
        let finish = self.finish_reason.clone().unwrap_or_else(|| {
            if self.tools.is_empty() { "stop".to_string() } else { "tool_calls".to_string() }
        });
        // Some lanes (llm_utils_chat) report "stop" even when tool calls were
        // emitted; OpenAI semantics want "tool_calls" whenever they are.
        let finish = if !self.tools.is_empty() && finish == "stop" {
            "tool_calls".to_string()
        } else {
            finish
        };
        out.push_str(&self.chunk(json!({}), Some(&finish)));
        if self.include_usage {
            if let Some(u) = &self.usage {
                let payload = json!({
                    "id": self.resp_id,
                    "object": "chat.completion.chunk",
                    "created": self.created,
                    "model": self.model_id,
                    "choices": [],
                    "usage": u,
                });
                out.push_str(&format!("data: {payload}\n\n"));
            }
        }
        out
    }
}

/// Collect a translated OpenAI SSE stream (as produced by Translator) into
/// one chat.completion object.
pub fn collect_completion(text: &str) -> Value {
    #[derive(Default)]
    struct TcAcc { id: String, name: String, args: String }
    let mut id = String::new();
    let mut model = String::new();
    let mut created: Value = json!(0);
    let mut usage: Option<Value> = None;
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tools: BTreeMap<usize, TcAcc> = BTreeMap::new();
    let mut finish: Option<String> = None;

    for line in text.lines() {
        let Some(data) = line.strip_prefix("data:").map(|s| s.trim()) else { continue };
        if data == "[DONE]" { break; }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else { continue };
        if id.is_empty() { id = chunk["id"].as_str().unwrap_or("").to_string(); }
        if model.is_empty() { model = chunk["model"].as_str().unwrap_or("").to_string(); }
        if created == json!(0) { created = chunk["created"].clone(); }
        if chunk.get("usage").is_some_and(|u| !u.is_null()) {
            usage = Some(chunk["usage"].clone());
        }
        let Some(choices) = chunk["choices"].as_array() else { continue };
        for choice in choices {
            let delta = &choice["delta"];
            if let Some(s) = delta["content"].as_str() { content.push_str(s); }
            if let Some(s) = delta["reasoning_content"].as_str() { reasoning.push_str(s); }
            if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                for (pos, tc) in tcs.iter().enumerate() {
                    let idx = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(pos as u64) as usize;
                    let acc = tools.entry(idx).or_default();
                    if let Some(s) = tc.get("id").and_then(|v| v.as_str()) {
                        if !s.is_empty() { acc.id = s.to_string(); }
                    }
                    if let Some(s) = tc["function"]["name"].as_str() {
                        if !s.is_empty() { acc.name.push_str(s); }
                    }
                    if let Some(s) = tc["function"]["arguments"].as_str() {
                        acc.args.push_str(s);
                    }
                }
            }
            if let Some(f) = choice["finish_reason"].as_str() {
                if !f.is_empty() { finish = Some(f.to_string()); }
            }
        }
    }

    let mut msg = json!({"role": "assistant", "content": content});
    if !reasoning.is_empty() {
        msg["reasoning_content"] = json!(reasoning);
    }
    let tcs: Vec<Value> = tools
        .values()
        .filter(|t| !t.id.is_empty() || !t.name.is_empty())
        .map(|t| json!({
            "id": t.id,
            "type": "function",
            "function": {"name": t.name, "arguments": t.args}
        }))
        .collect();
    let has_tools = !tcs.is_empty();
    if has_tools {
        msg["tool_calls"] = Value::Array(tcs);
    }
    let mut finish_reason = finish.unwrap_or_else(|| {
        if has_tools { "tool_calls".to_string() } else { "stop".to_string() }
    });
    if has_tools && finish_reason == "stop" {
        finish_reason = "tool_calls".to_string();
    }
    let mut top = json!({
        "id": if id.is_empty() { format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()) } else { id },
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "message": msg, "finish_reason": finish_reason}],
    });
    if let Some(u) = usage {
        top["usage"] = u;
    }
    top
}
