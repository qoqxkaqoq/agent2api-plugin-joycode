//! 彩网关（https://api-ai.jd.com/api）签名 URL、请求头与业务 JSON 查询。
//! 签名规则与官方客户端 sn() 及 magpie 插件一致：
//!   按 key 排序取非空值以 & 连接后做 HMAC-SHA256，时间戳 t 每次请求重新生成。

use agent2api_wasm_sdk::{self as sdk, http, json, Error, Result, Value};
use hmac::{Hmac, Mac};
use sha2::Sha256;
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

pub fn gateway_headers(pt_key: &str, tenant: &str, login_type: &str) -> Value {
    let login_type = if login_type.trim().is_empty() { DEFAULT_LOGIN_TYPE } else { login_type.trim() };
    let mut headers = json!({
        "Content-Type": "application/json; charset=UTF-8",
        "Accept": "application/json, text/event-stream, */*",
        "ptKey": pt_key,
        "loginType": login_type,
        "X-JoyCode-Caller": "IDE",
        "X-JoyCode-IDE-Version": settings::ide_version(),
    });
    if !tenant.trim().is_empty() {
        headers["tenant"] = json!(encode_uri_component(tenant.trim()));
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
    let response = http::open_timeout("POST", &url, gateway_headers(pt_key, tenant, login_type), Some(body), timeout_ms)?;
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
    fn encode_component_matches_js() {
        assert_eq!(encode_uri_component("tenant_abc"), "tenant_abc");
        assert_eq!(encode_uri_component("京东云/企业 A&B"), "%E4%BA%AC%E4%B8%9C%E4%BA%91%2F%E4%BC%81%E4%B8%9A%20A%26B");
    }
}
