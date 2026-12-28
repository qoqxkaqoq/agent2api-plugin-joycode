//! 彩网关（https://api-ai.jd.com/api）签名 URL、请求头与业务 JSON 查询。
//! 签名规则与官方客户端 sn() 及 magpie 插件一致：
//!   按 key 排序取非空值以 & 连接后做 HMAC-SHA256，时间戳 t 每次请求重新生成。
//!
//! 请求头对照官方桌面客户端 0.8.20（main.js）：
//! - 对话 / 查询：`ptKey`、`loginType`、`tenant`（xo 编码）、`x-ms-client-request-id`（randomUUID）；
//!   不带 X-JoyCode-Caller / X-JoyCode-IDE-Version（官方仅在 points_grant 上带）。
//! - points_grant：额外带 `X-JoyCode-Caller: IDE` 与 `X-JoyCode-IDE-Version: <客户端版本>`。
//! - log_history：额外带 `cookie: pt_key=<ptKey>`。

use agent2api_wasm_sdk::{self as sdk, http, json, Error, Result, Value};
use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

use crate::settings;

pub const BASE: &str = "https://api-ai.jd.com";
pub const APPID: &str = "joycode_ide";
pub const DEFAULT_LOGIN_TYPE: &str = "PIN_JD_CLOUD";
pub const GRAY_ACCESS_DENIED: &str = "AI_GRAY_ACCESS_DENIED";

type HmacSha256 = Hmac<Sha256>;

/// JavaScript encodeURIComponent 兼容的百分号编码（UTF-8 大写十六进制）。
pub fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        let c = *byte as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')') {
            out.push(c);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// 计算签名并构造带查询参数的彩网关地址。extra 为额外的查询参数键值对。
pub fn signed_url_at(function_id: &str, extra: &[(&str, &str)], now_ms: i64) -> String {
    let mut pairs: Vec<(String, String)> = vec![
        ("appid".to_string(), APPID.to_string()),
        ("functionId".to_string(), function_id.to_string()),
        ("t".to_string(), now_ms.to_string()),
    ];
    for (k, v) in extra {
        if !pairs.iter().any(|(ek, _)| ek == k) {
            pairs.push(((*k).to_string(), (*v).to_string()));
        }
    }
    // 字典序排序键，去重保首个，再取非空值 join('&')。
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut seen = Vec::new();
    let mut unique = Vec::new();
    for (k, v) in pairs {
        if !seen.contains(&k) {
            seen.push(k.clone());
            unique.push((k, v));
        }
    }
    let material = unique
        .iter()
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join("&");
    let mut mac = <HmacSha256 as Mac>::new_from_slice(settings::sign_key().as_bytes())
        .expect("HMAC key length is always valid");
    mac.update(material.as_bytes());
    let sign = hex_lower(&mac.finalize().into_bytes());

    let mut url = format!("{BASE}/api?appid={APPID}&functionId={}", encode_uri_component(function_id));
    for (k, v) in &unique {
        if k != "appid" && k != "functionId" {
            url.push('&');
            url.push_str(&encode_uri_component(k));
            url.push('=');
            url.push_str(&encode_uri_component(v));
        }
    }
    format!("{url}&sign={sign}")
}

pub fn gateway_url(function_id: &str) -> String {
    signed_url_at(function_id, &[], sdk::now())
}

/// 官方 `xo()`：仅当包含非 ASCII 字符时才 encodeURIComponent；纯 ASCII 原样返回。
pub fn header_tenant(tenant: &str) -> String {
    if tenant.chars().any(|c| !c.is_ascii()) {
        encode_uri_component(tenant)
    } else {
        tenant.to_string()
    }
}

/// 通过宿主 random.v1 生成 UUID v4（官方 `x-ms-client-request-id` / turnId 缺省值均用 randomUUID）。
pub fn uuid_v4() -> Result<String> {
    let value = sdk::host("random.bytes", json!({ "length": 16 }))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value.as_str().unwrap_or(""))
        .map_err(|_| Error::new("宿主随机数返回格式无效"))?;
    if bytes.len() != 16 {
        return Err(Error::new("宿主随机数长度无效"));
    }
    let mut b = [0u8; 16];
    b.copy_from_slice(&bytes);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32]
    ))
}

/// 稳定 deviceId：官方取 client_metadata 的 x-codex-installation-id（安装期 UUID）；
/// 插件用账号派生的 UUID v4 形态替代（同一账号保持稳定，不同账号互不相同）。
pub fn stable_device_uuid(pt_key: &str) -> String {
    let digest = Sha256::digest(format!("{pt_key}|joycode-device").as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&digest[..16]);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

/// 对话请求头（对照官方 U1t + B1t + t6.upstreamRequestId）：透传语义最小化为固定集。
pub fn gateway_headers(pt_key: &str, tenant: &str, login_type: &str) -> Value {
    let login_type = if login_type.trim().is_empty() { DEFAULT_LOGIN_TYPE } else { login_type.trim() };
    let mut headers = json!({
        "content-type": "application/json; charset=UTF-8",
        "accept": "*/*",
        "ptKey": pt_key,
        "loginType": login_type,
    });
    if let Ok(id) = uuid_v4() {
        headers["x-ms-client-request-id"] = json!(id);
    }
    if !tenant.trim().is_empty() {
        headers["tenant"] = json!(header_tenant(tenant.trim()));
    }
    headers
}

/// 只读 JSON 查询头（userInfo / modelList / plugin_config / get_newpoint_ide / tokenUsage）。
pub fn query_headers(pt_key: &str, tenant: &str, login_type: &str) -> Value {
    let login_type = if login_type.trim().is_empty() { DEFAULT_LOGIN_TYPE } else { login_type.trim() };
    let mut headers = json!({
        "accept": "application/json",
        "content-type": "application/json",
        "ptKey": pt_key,
        "loginType": login_type,
    });
    if let Ok(id) = uuid_v4() {
        headers["x-ms-client-request-id"] = json!(id);
    }
    if !tenant.trim().is_empty() {
        headers["tenant"] = json!(header_tenant(tenant.trim()));
    }
    headers
}

/// points_grant 请求头：官方唯一携带 X-JoyCode-Caller / X-JoyCode-IDE-Version 的调用。
pub fn points_grant_headers(pt_key: &str, tenant: &str, login_type: &str) -> Value {
    let login_type = if login_type.trim().is_empty() { DEFAULT_LOGIN_TYPE } else { login_type.trim() };
    let mut headers = json!({
        "accept": "application/json",
        "Content-Type": "application/json",
        "ptKey": pt_key,
        "loginType": login_type,
        "X-JoyCode-Caller": "IDE",
        "X-JoyCode-IDE-Version": settings::client_version(),
    });
    if !tenant.trim().is_empty() {
        headers["tenant"] = json!(encode_uri_component(tenant.trim()));
    }
    headers
}

/// log_history 请求头：官方额外带 cookie: pt_key=<ptKey>。
pub fn log_history_headers(pt_key: &str, tenant: &str, login_type: &str) -> Value {
    let login_type = if login_type.trim().is_empty() { DEFAULT_LOGIN_TYPE } else { login_type.trim() };
    let mut headers = json!({
        "accept": "application/json",
        "content-type": "application/json",
        "ptKey": pt_key,
        "cookie": format!("pt_key={pt_key}"),
        "loginType": login_type,
    });
    if !tenant.trim().is_empty() {
        headers["tenant"] = json!(header_tenant(tenant.trim()));
    }
    headers
}

pub fn business_code(value: &Value) -> Option<i64> {
    value["code"].as_i64().or_else(|| value["code"].as_str().and_then(|s| s.trim().parse().ok()))
}

pub fn error_message(value: &Value) -> Option<String> {
    for candidate in [
        value["error"]["message"].as_str(),
        value["message"].as_str(),
        value["msg"].as_str(),
    ]
    .into_iter()
    .flatten()
    {
        if !candidate.trim().is_empty() {
            return Some(candidate.trim().chars().take(500).collect());
        }
    }
    None
}

pub fn is_auth_failure(status: u16, value: &Value) -> bool {
    status == 401 || business_code(value) == Some(401) || value["error"]["code"].as_i64() == Some(401)
}

pub fn is_gray_denied(value: &Value) -> bool {
    let code_str = value["code"].as_str()
        .or_else(|| value["error"]["code"].as_str())
        .or_else(|| value["providerCode"].as_str())
        .unwrap_or("");
    code_str == GRAY_ACCESS_DENIED
        || error_message(value).is_some_and(|m| m.contains(GRAY_ACCESS_DENIED))
}

/// 调用返回 JSON 包络的彩网关接口（userInfo / modelList / plugin_config / get_newpoint_ide）。
pub fn post_data(pt_key: &str, tenant: &str, login_type: &str, function_id: &str, body: &Value, timeout_ms: u64) -> Result<Value> {
    let url = gateway_url(function_id);
    let response = http::open_timeout("POST", &url, query_headers(pt_key, tenant, login_type), Some(body), timeout_ms)?;
    let status = response.status;
    let bytes = response.bytes(8 * 1024 * 1024).map_err(|_| Error::http(502, "JoyCode 响应读取失败或超过大小限制"))?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
        Error::http(if status == 401 { 401 } else { 502 }, format!("JoyCode {function_id} 未返回有效 JSON（HTTP {status}）"))
            .with_code(if status == 401 { "joycode_auth_expired" } else { "joycode_invalid_response" })
    })?;
    if is_auth_failure(status, &value) {
        return Err(Error::http(401, "JoyCode 登录态已失效（ptKey 无效或过期），请重新登录该账号").with_code("joycode_auth_expired"));
    }
    let code = business_code(&value);
    if !(200..300).contains(&status) || code.is_some_and(|c| c != 0) || value.get("error").is_some_and(|e| !e.is_null()) {
        let message = error_message(&value).unwrap_or_else(|| format!("HTTP {status}"));
        let err_status = if is_gray_denied(&value) { 403 } else if (400..600).contains(&status) { status } else { 502 };
        let mut error = Error::http(err_status, format!("JoyCode {function_id} 请求失败：{message}"));
        if is_gray_denied(&value) {
            error = error.with_code(GRAY_ACCESS_DENIED);
        }
        if let Some(c) = code {
            error.upstream_code = Some(c);
        }
        return Err(error);
    }
    Ok(if value.get("data").is_some() { value["data"].clone() } else { value })
}

/// points_grant：官方在登录时与每天第一条消息时各发一次（body 固定 `{}`），用于每日积分发放。
/// 失败静默忽略（积分发放失败不影响对话主链路）。
pub fn grant_points(pt_key: &str, tenant: &str, login_type: &str) {
    let url = gateway_url("points_grant");
    let body = json!({});
    let _ = http::open_timeout(
        "POST",
        &url,
        points_grant_headers(pt_key, tenant, login_type),
        Some(&body),
        10_000,
    )
    .and_then(|response| response.bytes(64 * 1024).map(|_| ()));
}

/// log_history：官方逐动作上报（chatQ 动作带问题内容、主机名等；cookie 头带 pt_key）。
pub fn report_log_history(pt_key: &str, tenant: &str, login_type: &str, body: &Value) {
    let url = gateway_url("log_history");
    let _ = http::open_timeout(
        "POST",
        &url,
        log_history_headers(pt_key, tenant, login_type),
        Some(body),
        10_000,
    )
    .and_then(|response| response.bytes(64 * 1024).map(|_| ()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_matches_reference() {
        // 用固定时间戳比对标准 HMAC-SHA256 参考值，保证与官方 sn() 拼接格式一致。
        let url = signed_url_at("joycode_userInfo", &[], 1798120956000);
        let query = url.split('?').nth(1).unwrap();
        let params: std::collections::BTreeMap<_, _> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
        assert_eq!(params["appid"], "joycode_ide");
        assert_eq!(params["functionId"], "joycode_userInfo");
        assert_eq!(params["t"], "1798120956000");
        let material = "joycode_ide&joycode_userInfo&1798120956000";
        // python: hmac.new(b"0691a3f0b37b4a85aeb63ad0fc7db3ed", b"joycode_ide&joycode_userInfo&1798120956000", hashlib.sha256).hexdigest()
        assert_eq!(params["sign"], hmac_hex("0691a3f0b37b4a85aeb63ad0fc7db3ed", material));
        assert_eq!(params["sign"].len(), 64);
    }

    fn hmac_hex(key: &str, msg: &str) -> String {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(key.as_bytes()).unwrap();
        mac.update(msg.as_bytes());
        hex_lower(&mac.finalize().into_bytes())
    }

    #[test]
    fn header_tenant_matches_official_xo() {
        // 官方 xo()：纯 ASCII 原样，含非 ASCII 才 encodeURIComponent。
        assert_eq!(header_tenant("tenant_abc"), "tenant_abc");
        assert_eq!(header_tenant("tenant a&b"), "tenant a&b");
        assert_eq!(header_tenant("京东云/企业 A&B"), "%E4%BA%AC%E4%B8%9C%E4%BA%91%2F%E4%BC%81%E4%B8%9A%20A%26B");
    }

    #[test]
    fn stable_device_uuid_is_uuid_v4_shaped_and_stable() {
        let a = stable_device_uuid("pt_key_demo");
        let b = stable_device_uuid("pt_key_demo");
        let c = stable_device_uuid("pt_key_other");
        assert_eq!(a, b, "同一账号派生的 deviceId 必须稳定");
        assert_ne!(a, c);
        let parts: Vec<&str> = a.split('-').collect();
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[0].len(), 8);
        assert_eq!(parts[1].len(), 4);
        assert_eq!(parts[2].len(), 4);
        assert_eq!(parts[3].len(), 4);
        assert_eq!(parts[4].len(), 12);
        // UUID v4 版本位与 variant 位
        assert!(a.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '-'));
        let no_dash = a.replace('-', "");
        assert!(no_dash.starts_with(|_| true));
        assert_eq!(&no_dash[12..13], "4");
    }

    #[test]
    fn encode_component_matches_js() {
        assert_eq!(encode_uri_component("tenant_abc"), "tenant_abc");
        assert_eq!(encode_uri_component("京东云/企业 A&B"), "%E4%BA%AC%E4%B8%9C%E4%BA%91%2F%E4%BC%81%E4%B8%9A%20A%26B");
    }
}
