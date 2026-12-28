//! 账号凭据（ptKey）规范化、展示、身份提取与 joycode_userInfo 身份缓存。
//! secret 只保存票据与非敏感账号元数据；不读取本机环境变量或文件系统。

use agent2api_wasm_sdk::{self as sdk, json, Error, Result, Value};
use sha2::{Digest, Sha256};

use crate::gateway;

const IDENTITY_KEY: &str = "joycode_identity";
const IDENTITY_TTL_MS: i64 = 30 * 60 * 1000;

fn text(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| value[*key].as_str().map(str::trim).filter(|v| !v.is_empty()))
        .unwrap_or("")
        .to_string()
}

fn hex16(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// 从单个字符串解析 ptKey：支持裸 ptKey、~/.joycode/auth.json、登录回调 URL 或常见 JSON 包装。
/// 返回 (ptKey, tenant, loginType, erp)；erp 来自 auth.json 的 erp / joycode_fields.erp（官方 g1t 注入 body）。
pub fn extract_credential(raw: &str) -> Result<(String, String, String, String)> {
    let trimmed = raw.trim().trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Err(Error::http(400, "请提供 JoyCode ptKey、auth.json 内容或登录回调链接"));
    }
    if trimmed.len() > 1024 * 1024 {
        return Err(Error::http(400, "粘贴的凭据文本超过 1 MiB 大小限制"));
    }

    if trimmed.starts_with('{') {
        let value: Value = serde_json::from_str(trimmed)
            .map_err(|_| Error::http(400, "凭据 JSON 格式无效，请检查是否复制完整"))?;
        return extract_from_json(&value, 0);
    }

    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let parsed = url::Url::parse(trimmed)
            .map_err(|_| Error::http(400, "回调链接格式无效，请复制浏览器地址栏的完整网址"))?;
        let mut pt_key = String::new();
        let mut tenant = String::new();
        let mut login_type = String::new();
        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "pt_key" | "ptKey" => if pt_key.is_empty() { pt_key = v.trim().to_string() },
                "tenant" => if tenant.is_empty() { tenant = v.trim().to_string() },
                "loginType" | "login_type" => if login_type.is_empty() { login_type = v.trim().to_string() },
                _ => {}
            }
        }
        return validate_parts(pt_key, tenant, login_type, String::new());
    }

    validate_parts(trimmed.trim_matches(['"', '\'', '`']).to_string(), String::new(), String::new(), String::new())
}

fn erp_of_json(value: &Value) -> String {
    let erp = text(value, &["erp"]);
    if erp.is_empty() { text(&value["joycode_fields"], &["erp"]) } else { erp }
}

fn extract_from_json(value: &Value, depth: usize) -> Result<(String, String, String, String)> {
    if depth > 5 || !value.is_object() {
        return Err(Error::http(400, "凭据 JSON 中未找到 ptKey（tokens.access_token / pt_key）"));
    }
    if let Some(pt_key) = value["tokens"]["access_token"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        let tenant = text(value, &["tenant"]);
        let tenant = if tenant.is_empty() { text(&value["tokens"], &["tenant"]) } else { tenant };
        let login_type = text(value, &["login_type", "loginType"]);
        let erp = erp_of_json(value);
        return validate_parts(pt_key.to_string(), tenant, login_type, erp);
    }
    let direct = text(value, &["ptKey", "pt_key", "token", "accessToken", "access_token", "apiKey", "key"]);
    if !direct.is_empty() {
        let tenant = text(value, &["tenant"]);
        let login_type = text(value, &["loginType", "login_type"]);
        let erp = erp_of_json(value);
        return validate_parts(direct, tenant, login_type, erp);
    }
    for container in ["inputs", "secret", "auth", "payload", "data", "pluginSecret"] {
        if value[container].is_object() {
            if let Ok(found) = extract_from_json(&value[container], depth + 1) {
                return Ok(found);
            }
        }
    }
    Err(Error::http(400, "凭据 JSON 中未找到 ptKey（请粘贴完整 auth.json 或直接粘贴 ptKey）"))
}

fn validate_parts(pt_key: String, tenant: String, login_type: String, erp: String) -> Result<(String, String, String, String)> {
    if pt_key.len() < 8 || pt_key.len() > 8192 || pt_key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(Error::http(400, "ptKey 格式无效：应为不含空白字符的 JoyCode 登录票据"));
    }
    let tenant = tenant.trim().to_string();
    let login_type = if login_type.trim().is_empty() { gateway::DEFAULT_LOGIN_TYPE.to_string() } else { login_type.trim().to_string() };
    let erp = erp.trim().chars().take(256).collect::<String>();
    Ok((pt_key, tenant, login_type, erp))
}

fn build_secret(pt_key: String, tenant: String, login_type: String, erp: String) -> Value {
    let id = format!("joycode-{}", hex16(&format!("{pt_key}|{tenant}")));
    json!({
        "id": id,
        "ptKey": pt_key,
        "tenant": tenant,
        "loginType": login_type,
        "erp": erp,
    })
}

/// 用 joycode_userInfo 校验票据并补全 userId / tenant / orgFullName。
/// 仅明确鉴权失败（401 / code=401）或缺少 userId 时拒绝；暂时性网络错误保留凭据由后续请求再取身份。
pub fn enrich_and_verify(mut secret: Value, strict: bool) -> Result<Value> {
    let pt_key = text(&secret, &["ptKey"]);
    let tenant = text(&secret, &["tenant"]);
    let login_type = text(&secret, &["loginType"]);
    match gateway::post_data(&pt_key, &tenant, &login_type, "joycode_userInfo", &json!({}), 15_000) {
        Ok(data) => {
            let user_id = text(&data, &["userId"]);
            if user_id.is_empty() {
                return Err(Error::http(401, "JoyCode 未返回有效的 userId，请重新登录后再试").with_code("joycode_auth_expired"));
            }
            secret["userId"] = json!(user_id);
            let user_tenant = text(&data, &["tenant"]);
            if !user_tenant.is_empty() {
                secret["tenant"] = json!(user_tenant);
            }
            secret["orgFullName"] = json!(text(&data, &["orgFullName"]));
            let erp = text(&data, &["erp"]);
            if !erp.is_empty() {
                secret["erp"] = json!(erp.chars().take(256).collect::<String>());
            }
            if text(&secret, &["name"]).is_empty() {
                let label = text(&data, &["userName", "erp", "realName"]);
                secret["name"] = if label.is_empty() { json!(format!("JoyCode {user_id}")) } else { json!(label) };
            }
        }
        Err(error) => {
            if error.status == Some(401) || error.code.as_deref() == Some("joycode_auth_expired") {
                return Err(error);
            }
            if strict {
                return Err(error);
            }
        }
    }
    Ok(secret)
}

pub fn normalized_account(mut secret: Value) -> Value {
    let id = identity(&secret).unwrap_or_else(|_| "joycode-account".to_string());
    secret["id"] = json!(id.clone());
    let public = view(&secret);
    json!({ "identity": id, "public": public, "secret": secret, "desktop": false })
}

fn manual_fields<'a>(outer: &'a Value) -> &'a Value {
    if outer.get("inputs").is_some_and(Value::is_object) { &outer["inputs"] } else { outer }
}

pub fn normalize(params: &Value) -> Result<Value> {
    let source = &params["source"];
    let (raw, name_hint, tenant_override, login_type_override) = match source["kind"].as_str() {
        Some("manual") => {
            let fields = manual_fields(&source["payload"]);
            let token = text(fields, &["token", "ptKey", "apiKey"]);
            let tenant = text(fields, &["tenant"]);
            let login_type = text(fields, &["loginType"]);
            let name = text(fields, &["name"]);
            (token, name, tenant, login_type)
        }
        Some("file_text") => {
            let content = source["content"].as_str().ok_or_else(|| Error::http(400, "凭据文件内容必须是文本"))?;
            let (pt_key, tenant, login_type, erp) = extract_credential(content)?;
            let mut secret = build_secret(pt_key, tenant, login_type, erp);
            secret = enrich_and_verify(secret, false)?;
            return Ok(normalized_account(secret));
        }
        _ => {
            // 兼容直接传入 { secret: { ptKey: ... } } 的调用形式。
            if let Some(pt_key) = params["secret"]["ptKey"].as_str().filter(|s| !s.is_empty()) {
                let raw = pt_key.to_string();
                let tenant = text(&params["secret"], &["tenant"]);
                let login_type = text(&params["secret"], &["loginType"]);
                (raw, String::new(), tenant, login_type)
            } else {
                return Err(Error::http(400, "请粘贴 JoyCode ptKey、完整 auth.json 内容，或使用浏览器登录"));
            }
        }
    };

    let (pt_key, mut tenant, mut login_type, erp) = extract_credential(&raw)?;
    if !tenant_override.is_empty() { tenant = tenant_override; }
    if !login_type_override.is_empty() { login_type = login_type_override; }
    let mut secret = build_secret(pt_key, tenant, login_type, erp);
    if !name_hint.is_empty() && !name_hint.chars().any(char::is_control) {
        secret["name"] = json!(name_hint.chars().take(80).collect::<String>());
    }
    secret = enrich_and_verify(secret, false)?;
    Ok(normalized_account(secret))
}

pub fn identity(secret: &Value) -> Result<String> {
    let id = text(secret, &["id"]);
    if !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control) {
        return Ok(id);
    }
    let pt_key = text(secret, &["ptKey"]);
    if pt_key.is_empty() {
        return Err(Error::http(400, "JoyCode 账号缺少 ptKey"));
    }
    Ok(format!("joycode-{}", hex16(&format!("{pt_key}|{}", text(secret, &["tenant"])))))
}

fn tail(key: &str) -> String {
    key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect()
}

pub fn view(secret: &Value) -> Value {
    let pt_key = text(secret, &["ptKey"]);
    let user_id = text(secret, &["userId"]);
    let tenant = text(secret, &["tenant"]);
    let mut name = text(secret, &["name"]);
    if name.is_empty() || !pt_key.is_empty() && name.contains(&pt_key) {
        name = if user_id.is_empty() { format!("JoyCode {}", tail(&pt_key)) } else { format!("JoyCode {user_id}") };
    }
    json!({
        "name": name,
        "userId": user_id,
        "tenant": tenant,
        "tokenTail": tail(&pt_key),
        "hasSession": !pt_key.is_empty(),
        "longLived": true,
        "canRefresh": false
    })
}

pub fn current_secret() -> Result<Value> {
    let record = sdk::account()?;
    if sdk::account_disabled(&record) {
        return Err(Error::http(403, "JoyCode 账号已停用"));
    }
    let secret = record["secret"].clone();
    if text(&secret, &["ptKey"]).is_empty() {
        return Err(Error::http(401, "JoyCode 账号缺少 ptKey，请重新登录").with_code("joycode_auth_expired"));
    }
    Ok(secret)
}

pub fn pt_key(secret: &Value) -> Result<String> {
    let key = text(secret, &["ptKey"]);
    if key.is_empty() {
        Err(Error::http(401, "JoyCode 账号缺少 ptKey，请重新登录").with_code("joycode_auth_expired"))
    } else {
        Ok(key)
    }
}

pub fn tenant_of(secret: &Value) -> String { text(secret, &["tenant"]) }
pub fn login_type_of(secret: &Value) -> String { text(secret, &["loginType"]) }

fn account_state_get(key: &str) -> Option<agent2api_wasm_sdk::state::Snapshot> {
    agent2api_wasm_sdk::state::get(agent2api_wasm_sdk::state::Scope::Account, key, 1)
        .ok()
        .filter(|snapshot| snapshot.compatible)
}

fn account_state_put(key: &str, value: Value, ttl_ms: i64) {
    if let Some(snapshot) = account_state_get(key) {
        let _ = agent2api_wasm_sdk::state::compare_exchange(
            agent2api_wasm_sdk::state::Scope::Account,
            key,
            1,
            snapshot.revision,
            value,
            ttl_ms,
        );
    }
}

/// 获取网关注入所需的 { userId, tenant, orgFullName }。
/// 优先读按账号缓存（30 分钟）；force 时强制重新请求 joycode_userInfo（用于灰度拒绝恢复）。
pub fn identity_info(secret: &Value, force: bool) -> Result<Value> {
    if !force {
        if let Some(snapshot) = account_state_get(IDENTITY_KEY) {
            if !text(&snapshot.value, &["userId"]).is_empty() {
                return Ok(json!({
                    "userId": text(&snapshot.value, &["userId"]),
                    "tenant": text(&snapshot.value, &["tenant"]),
                    "orgFullName": text(&snapshot.value, &["orgFullName"]),
                }));
            }
        }
        let cached_user = text(secret, &["userId"]);
        if !cached_user.is_empty() {
            let value = json!({
                "userId": cached_user,
                "tenant": text(secret, &["tenant"]),
                "orgFullName": text(secret, &["orgFullName"]),
            });
            account_state_put(IDENTITY_KEY, value.clone(), IDENTITY_TTL_MS);
            return Ok(value);
        }
    }

    let key = pt_key(secret)?;
    let data = gateway::post_data(&key, &tenant_of(secret), &login_type_of(secret), "joycode_userInfo", &json!({}), 15_000)?;
    let user_id = text(&data, &["userId"]);
    if user_id.is_empty() {
        return Err(Error::http(401, "JoyCode 未返回账号身份（userId），请重新登录该账号").with_code("joycode_auth_expired"));
    }
    let tenant = {
        let t = text(&data, &["tenant"]);
        if t.is_empty() { tenant_of(secret) } else { t }
    };
    let value = json!({
        "userId": user_id,
        "tenant": tenant,
        "orgFullName": text(&data, &["orgFullName"]),
    });
    account_state_put(IDENTITY_KEY, value.clone(), IDENTITY_TTL_MS);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_auth_json() {
        let raw = r#"{"tokens":{"access_token":"MTc5OD1234567890abcdef","refresh_token":"MTc5OD1234567890abcdef"},"tenant":"tenant_demo","login_type":"PIN_JD_CLOUD","userName":"alice"}"#;
        let (k, t, lt, erp) = extract_credential(raw).unwrap();
        assert_eq!(erp, "");
        assert_eq!(k, "MTc5OD1234567890abcdef");
        assert_eq!(t, "tenant_demo");
        assert_eq!(lt, "PIN_JD_CLOUD");
    }

    #[test]
    fn parses_callback_url() {
        let url = "http://localhost:39123/?authPort=39123&authKey=abc123&pt_key=MY_PTK_1234567890&loginType=PIN_JD_CLOUD&tenant=tenant%20a";
        let (k, t, lt, _) = extract_credential(url).unwrap();
        assert_eq!(k, "MY_PTK_1234567890");
        assert_eq!(t, "tenant a");
        assert_eq!(lt, "PIN_JD_CLOUD");
    }

    #[test]
    fn rejects_invalid() {
        assert!(extract_credential("").is_err());
        assert!(extract_credential("short").is_err());
        assert!(extract_credential("{\"foo\":1}").is_err());
    }
}
