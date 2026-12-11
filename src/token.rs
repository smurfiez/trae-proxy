// Trae IDE login-token loading (macOS / Windows / Linux).
//
// Sources, in order: TRAE_ACCESS_TOKEN env, the Trae IDE's own credential
// store (storage.json, per region edition), then the plain JWT file
// (~/.trae-cn/trae-jwt-token). The IDE store value
// ("iCubeAuthInfo://icube.cloudide") is either plaintext JSON (SG/international
// edition) or a base64 "tc" blob: tag(6) || random(32) || AES-128-CBC
// ciphertext, where key/iv derive from SHA512(random) chained with a fixed
// salt (the key material comes from the ciphertext itself — no keychain
// involved; this mirrors the format Trae itself uses on every OS).
//
// Refresh: POST {account}/cloudide/api/v3/trae/oauth/ExchangeToken with the
// stored refresh token (consumer flow). On success the new session is
// persisted back into storage.json (re-encrypted for tc editions) so restarts
// and the IDE keep seeing a valid token; the IDE may also overwrite it —
// races are benign because refresh tokens are not single-use.

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const SALT_HEX: &str = "4dd4c2e6b83162090e52b3c7a6733ba41cb2462b829ab58a196b39db57177524f49baf7f08e8d68d26a72e37c1a95a2f1f05a51892aef2949732b62a38aadd58";
const TC_TAG: [u8; 6] = [0x74, 0x63, 0x05, 0x10, 0x00, 0x00]; // "tc\x05\x10\x00\x00"
const DEFAULT_CLIENT_ID: &str = "ono9krqynydwx5";

#[derive(Clone)]
pub struct Region {
    pub intl: bool,
    pub app: &'static str,
    pub core_candidates: &'static [&'static str],
    pub account_default: &'static str,
    pub pay_candidates: &'static [&'static str],
}

pub fn region() -> Region {
    let intl = std::env::var("TRAE_REGION")
        .map(|v| v.trim().eq_ignore_ascii_case("intl"))
        .unwrap_or(false);
    if intl {
        Region {
            intl: true,
            app: "Trae",
            core_candidates: &[
                "https://core-normal.traeapi.us",
                "https://core-normal.trae.ai",
                "https://coresg-normal.trae.ai",
            ],
            account_default: "https://grow-normal.trae.ai",
            pay_candidates: &["https://grow-normal.traeapi.us", "https://grow-normal.trae.ai"],
        }
    } else {
        Region {
            intl: false,
            app: "Trae CN",
            core_candidates: &["https://trae-api-cn.mchost.guru"],
            account_default: "https://api.trae.cn",
            pay_candidates: &["https://api.trae.cn"],
        }
    }
}

#[derive(Clone, PartialEq)]
enum SourceKind {
    Env,
    JwtFile,
    StorageTc,
    StoragePlain,
}

#[derive(Clone)]
pub struct Session {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub user_id: String,
    #[allow(dead_code)]
    pub tenant_id: String,
    pub machine_id: String,
    pub dev_device_id: String,
    pub expired_at: Option<String>,
    pub account_host: String,
    #[allow(dead_code)]
    pub region_intl: bool,
    source: SourceKind,
    storage_path: Option<PathBuf>,
    plain: Option<Value>,
}

fn home() -> Option<PathBuf> {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .map(PathBuf::from)
}

/// Electron user-data dir for a Trae edition, per platform.
fn user_data_dir(app: &str) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        home()?.join("Library/Application Support").join(app).into()
    }
    #[cfg(target_os = "linux")]
    {
        let base = std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| home()?.join(".config").into());
        base?.join(app).into()
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var("APPDATA").ok()?;
        PathBuf::from(appdata).join(app).into()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = app;
        None
    }
}

fn storage_path(reg: &Region) -> Option<PathBuf> {
    user_data_dir(reg.app)?
        .join("User/globalStorage/storage.json")
        .into()
}

#[allow(dead_code)]
pub fn short_hostname() -> String {
    static H: OnceLock<String> = OnceLock::new();
    H.get_or_init(|| {
        if let Ok(out) = Command::new("hostname").output() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let short = s.split('.').next().unwrap_or("").to_string();
            if !short.is_empty() {
                return short;
            }
        }
        std::env::var("HOSTNAME").unwrap_or_else(|_| "unknown-host".to_string())
    })
    .clone()
}

/// Best-effort decode of a JWT payload segment (no signature verification —
/// used only to recover user/tenant ids for request headers).
fn jwt_data_claims(token: &str) -> Value {
    let Some(seg) = token.split('.').nth(1) else { return Value::Null };
    let pad = (4 - seg.len() % 4) % 4;
    let padded = format!("{}{}", seg, "=".repeat(pad));
    match B64.decode(padded.as_bytes()) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| v.get("data").cloned())
            .unwrap_or(Value::Null),
        Err(_) => Value::Null,
    }
}

fn hex_decode(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap_or(0))
        .collect()
}

fn tc_keys(random: &[u8]) -> ([u8; 16], [u8; 16]) {
    use sha2::{Digest, Sha512};
    let salt = hex_decode(SALT_HEX);
    let h1 = Sha512::digest(random);
    let mut input = Vec::with_capacity(h1.len() + salt.len());
    input.extend_from_slice(&h1);
    input.extend_from_slice(&salt);
    let h2 = Sha512::digest(&input);
    let mut key = [0u8; 16];
    let mut iv = [0u8; 16];
    key.copy_from_slice(&h2[..16]);
    iv.copy_from_slice(&h2[16..32]);
    (key, iv)
}

/// Decrypt a base64 "tc" credential blob to its JSON text, verifying the
/// SHA512 integrity prefix. Returns None for other tags/formats.
fn tc_decrypt(b64: &str) -> Option<String> {
    use aes::Aes128;
    use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
    use sha2::{Digest, Sha512};
    let raw = B64.decode(b64.trim()).ok()?;
    if raw.len() < 38 + 16 || raw[..6] != TC_TAG {
        return None;
    }
    let (key, iv) = tc_keys(&raw[6..38]);
    let cipher = cbc::Decryptor::<Aes128>::new((&key).into(), (&iv).into());
    let pt = cipher.decrypt_padded_vec_mut::<Pkcs7>(&raw[38..]).ok()?;
    if pt.len() < 64 || pt[..64] != Sha512::digest(&pt[64..])[..] {
        return None;
    }
    String::from_utf8(pt[64..].to_vec()).ok()
}

/// Encrypt a credential JSON back into a base64 "tc" blob (for persist-after-refresh).
fn tc_encrypt(json_text: &str) -> String {
    use aes::Aes128;
    use cbc::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
    use sha2::{Digest, Sha512};
    let mut random = [0u8; 32];
    random[..16].copy_from_slice(&uuid::Uuid::new_v4().into_bytes());
    random[16..].copy_from_slice(&uuid::Uuid::new_v4().into_bytes());
    let (key, iv) = tc_keys(&random);
    let digest = Sha512::digest(json_text.as_bytes());
    let mut pt = Vec::with_capacity(64 + json_text.len());
    pt.extend_from_slice(&digest);
    pt.extend_from_slice(json_text.as_bytes());
    let cipher = cbc::Encryptor::<Aes128>::new((&key).into(), (&iv).into());
    let ct = cipher.encrypt_padded_vec_mut::<Pkcs7>(&pt);
    let mut blob = Vec::with_capacity(6 + 32 + ct.len());
    blob.extend_from_slice(&TC_TAG);
    blob.extend_from_slice(&random);
    blob.extend_from_slice(&ct);
    B64.encode(blob)
}

fn session_from_plain(plain: Value, source: SourceKind, reg: &Region) -> Option<Session> {
    let token = plain.get("token")?.as_str()?.to_string();
    let data = jwt_data_claims(&token);
    let user_id = plain
        .get("userId")
        .map(|v| match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| data.get("user_id").and_then(|v| v.as_str()).unwrap_or("").to_string());
    let tenant_id = data
        .get("tenant_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let account_host = plain
        .get("account")
        .and_then(|a| a.get("saasBootConfig"))
        .and_then(|s| s.get("apiHost"))
        .and_then(|v| v.as_str())
        .or_else(|| plain.get("host").and_then(|v| v.as_str()))
        .unwrap_or(reg.account_default)
        .trim_end_matches('/')
        .to_string();
    Some(Session {
        access_token: token,
        refresh_token: plain.get("refreshToken").and_then(|v| v.as_str()).map(|s| s.to_string()),
        user_id,
        tenant_id,
        machine_id: String::new(),
        dev_device_id: String::new(),
        expired_at: plain.get("expiredAt").and_then(|v| v.as_str()).map(|s| s.to_string()),
        account_host,
        region_intl: reg.intl,
        source,
        storage_path: None,
        plain: Some(plain),
    })
}

fn fill_device_ids(sess: &mut Session, store: &Value) {
    sess.machine_id = store
        .get("telemetry.machineId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    sess.dev_device_id = store
        .get("telemetry.devDeviceId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
}

fn load_storage_session(reg: &Region) -> Option<Session> {
    let path = storage_path(reg)?;
    let raw_text = std::fs::read_to_string(&path).ok()?;
    let store: Value = serde_json::from_str(&raw_text).ok()?;
    let entry = store.get("iCubeAuthInfo://icube.cloudide")?.as_str()?;
    let trimmed = entry.trim();
    let (plain, source) = if trimmed.starts_with('{') {
        (serde_json::from_str::<Value>(trimmed).ok()?, SourceKind::StoragePlain)
    } else {
        let text = tc_decrypt(trimmed)?;
        (serde_json::from_str::<Value>(&text).ok()?, SourceKind::StorageTc)
    };
    let mut sess = session_from_plain(plain, source, reg)?;
    fill_device_ids(&mut sess, &store);
    sess.storage_path = Some(path);
    Some(sess)
}

fn load_env_session(reg: &Region) -> Option<Session> {
    let t = std::env::var("TRAE_ACCESS_TOKEN").ok()?;
    if t.trim().is_empty() {
        return None;
    }
    let mut plain = serde_json::json!({"token": t.trim()});
    if let Ok(uid) = std::env::var("TRAE_USER_ID") {
        if !uid.trim().is_empty() {
            plain["userId"] = Value::String(uid.trim().to_string());
        }
    }
    if let Some(rt) = std::env::var("TRAE_REFRESH_TOKEN").ok().filter(|s| !s.trim().is_empty()) {
        plain["refreshToken"] = Value::String(rt);
    }
    let mut sess = session_from_plain(plain, SourceKind::Env, reg)?;
    // Best effort: pick up device ids if a local IDE store happens to exist.
    if let Some(path) = storage_path(reg) {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(store) = serde_json::from_str::<Value>(&raw) {
                fill_device_ids(&mut sess, &store);
            }
        }
    }
    Some(sess)
}

fn load_jwt_file_session(reg: &Region) -> Option<Session> {
    let dir = if reg.intl { ".trae" } else { ".trae-cn" };
    let path = home()?.join(dir).join("trae-jwt-token");
    let text = std::fs::read_to_string(path).ok()?;
    let tok = text.trim().to_string();
    if tok.is_empty() {
        return None;
    }
    let plain = serde_json::json!({"token": tok});
    let mut sess = session_from_plain(plain, SourceKind::JwtFile, reg)?;
    if let Some(sp) = storage_path(reg) {
        if let Ok(raw) = std::fs::read_to_string(&sp) {
            if let Ok(store) = serde_json::from_str::<Value>(&raw) {
                fill_device_ids(&mut sess, &store);
            }
        }
    }
    Some(sess)
}

/// Fresh load, ignoring the cache.
pub fn load_session(reg: &Region) -> Option<Session> {
    load_env_session(reg)
        .or_else(|| load_storage_session(reg))
        .or_else(|| load_jwt_file_session(reg))
}

struct Cache {
    sess: Session,
    at: Instant,
}

fn cache() -> &'static Mutex<Option<Cache>> {
    static C: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// Cached session (60s TTL). `force` re-reads the sources.
pub fn session(reg: &Region, force: bool) -> Option<Session> {
    let mut guard = cache().lock().ok()?;
    if !force {
        if let Some(c) = guard.as_ref() {
            if c.at.elapsed() < Duration::from_secs(60) {
                return Some(c.sess.clone());
            }
        }
    }
    let s = load_session(reg)?;
    *guard = Some(Cache { sess: s.clone(), at: Instant::now() });
    Some(s)
}

fn store_session(reg: &Region, s: Session) {
    if let Ok(mut guard) = cache().lock() {
        *guard = Some(Cache { sess: s, at: Instant::now() });
    }
    let _ = reg;
}

/// Persist a refreshed session back into storage.json (storage-sourced
/// sessions only). Best-effort: failures are logged by the caller via stderr.
fn persist(sess: &Session) -> Result<(), String> {
    let Some(path) = &sess.storage_path else { return Err("no storage path".into()) };
    let Some(mut plain) = sess.plain.clone() else { return Err("no plaintext session".into()) };
    plain["token"] = Value::String(sess.access_token.clone());
    if let Some(rt) = &sess.refresh_token {
        plain["refreshToken"] = Value::String(rt.clone());
    }
    if let Some(exp) = &sess.expired_at {
        plain["expiredAt"] = Value::String(exp.clone());
    }
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut store: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let value = match sess.source {
        SourceKind::StorageTc => tc_encrypt(&serde_json::to_string(&plain).map_err(|e| e.to_string())?),
        _ => serde_json::to_string(&plain).map_err(|e| e.to_string())?,
    };
    store["iCubeAuthInfo://icube.cloudide"] = Value::String(value);
    let out = serde_json::to_string(&store).map_err(|e| e.to_string())?;
    std::fs::write(path, out).map_err(|e| e.to_string())
}

/// Refresh the access token via the regional ExchangeToken endpoint
/// (consumer flow; enterprise account hosts are honoured via account_host).
/// On success the session is cached and persisted back to storage.json.
pub async fn refresh(http: &reqwest::Client, reg: &Region) -> Option<Session> {
    let current = session(reg, true)?;
    let refresh_token = current.refresh_token.clone()?;
    if current.user_id.is_empty() {
        return None;
    }
    let url = format!(
        "{}/cloudide/api/v3/trae/oauth/ExchangeToken",
        current.account_host.trim_end_matches('/')
    );
    let body = serde_json::json!({
        "ClientID": DEFAULT_CLIENT_ID,
        "RefreshToken": refresh_token,
        "ClientSecret": "-",
        "UserID": current.user_id,
    });
    let res = http
        .post(&url)
        .timeout(Duration::from_secs(10))
        .json(&body)
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    let v: Value = res.json().await.ok()?;
    // Envelopes: consumer {Result:{...}} / enterprise {code,message,Data:{...}}.
    let node = v
        .get("Data")
        .or_else(|| v.get("Result"))
        .or_else(|| v.get("data"))
        .cloned()
        .unwrap_or(v.clone());
    let new_token = node
        .get("Token")
        .or_else(|| node.get("token"))
        .and_then(|x| x.as_str())?
        .to_string();
    if new_token.is_empty() {
        return None;
    }
    let mut next = current.clone();
    next.access_token = new_token;
    if let Some(rt) = node
        .get("RefreshToken")
        .or_else(|| node.get("refreshToken"))
        .and_then(|x| x.as_str())
    {
        next.refresh_token = Some(rt.to_string());
    }
    if let Some(exp) = node
        .get("TokenExpireAt")
        .or_else(|| node.get("expiredAt"))
        .and_then(|x| x.as_str())
    {
        next.expired_at = Some(exp.to_string());
    }
    if let Some(plain) = &mut next.plain {
        plain["token"] = Value::String(next.access_token.clone());
        if let Some(rt) = &next.refresh_token {
            plain["refreshToken"] = Value::String(rt.clone());
        }
        if let Some(exp) = &next.expired_at {
            plain["expiredAt"] = Value::String(exp.clone());
        }
    }
    if let Err(e) = persist(&next) {
        eprintln!("[warn] token refresh succeeded but persist failed: {e}");
    }
    store_session(reg, next.clone());
    Some(next)
}
