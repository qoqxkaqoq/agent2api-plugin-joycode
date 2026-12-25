use agent2api_wasm_sdk::{json, Error, Value};

use crate::gateway;

/// 流内或 HTTP 非 2xx JSON 是否为业务错误（区别于正常对话 chunk / Anthropic message 事件）。
pub fn failed(value: &Value) -> bool {
    if !value.is_object() { return false; }
    if value.get("error").is_some_and(|e| !e.is_null() && e != &json!({})) {
        // OpenAI 流式 chunk 里 error 正常不存在；有些网关带 error: null。
        return true;
    }
    if value["type"] == "error" || value["status"] == "FAILED_RESPONSE" || value["type"] == "response.failed" {
        return true;
    }
    if let Some(code) = gateway::business_code(value) {
        // 对话成功帧带 choices / content / output 时不受通用 code 字段干扰。
        let looks_like_chat = value.get("choices").is_some()
            || value.get("content").is_some()
            || value.get("output").is_some()
            || value["object"] == json!("response");
        if code != 0 && !looks_like_chat { return true; }
    }
    false
}

pub fn failure_status(default_status: u16, value: &Value) -> u16 {
    if gateway::is_auth_failure(default_status, value) {
        return 401;
    }
    if gateway::is_gray_denied(value) {
        return 403;
    }
    if let Some(s) = value["error"]["status"].as_u64().or_else(|| value["error"]["statusCode"].as_u64()).or_else(|| value["status"].as_u64()) {
        if (400..600).contains(&s) { return s as u16; }
    }
    if (400..600).contains(&default_status) { default_status } else { 502 }
}

pub fn failure(default_status: u16, value: &Value, fallback_prefix: &str) -> Error {
    let status = failure_status(default_status, value);
    let code_str = value["error"]["code"].as_str().or_else(|| value["code"].as_str()).unwrap_or("");
    let message = gateway::error_message(value)
        .or_else(|| value["error"]["message"].as_str().map(str::to_string))
        .or_else(|| value["response"]["error"]["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| {
            if code_str.is_empty() { format!("{fallback_prefix} 请求被拒绝") } else { format!("{fallback_prefix} 请求失败（错误码 {code_str}）") }
        });
    let mut err = if status == 401 {
        Error::http(401, "JoyCode 登录已失效（ptKey 过期或被拒），请重新登录该账号").with_code("joycode_auth_expired")
    } else if status == 429 || gateway::business_code(value) == Some(1051) || code_str == "1051" {
        Error::http(429, message).with_code("joycode_rate_limited")
    } else {
        Error::http(status, message)
    };
    if gateway::is_gray_denied(value) {
        err = err.with_code(gateway::GRAY_ACCESS_DENIED);
    }
    if let Some(code) = gateway::business_code(value) {
        err.upstream_code = Some(code);
    }
    err
}

pub fn is_error_response(params: &Value) -> bool {
    let status = params["status"].as_u64().unwrap_or(502);
    status >= 400 || failed(&params["body"])
}

/// 宿主 classify RPC 把返回值反序列化为 proto::ErrorClass（serde tag = "kind" 的封闭枚举）：
/// 仅允许 quota_limited / token_expired / content_blocked / fatal，且必须有 message（非 token_expired 还需 status）。
/// 宿主非 strict 会话路径传入的 body 形如：
///   { "message": ..., "code": <上游数字码或 null>, "providerCode": <字符串 code>, "upstreamCode": ..., "resetAt"? }
pub fn classify(status: u16, body: &Value) -> Value {
    let marker = body["providerCode"].as_str()
        .or_else(|| body["error"]["code"].as_str())
        .or_else(|| body["code"].as_str())
        .unwrap_or("");
    let upstream_code = body["upstreamCode"].as_i64()
        .or_else(|| body["upstream_code"].as_i64())
        .or_else(|| body["code"].as_i64())
        .or_else(|| body["error"]["code"].as_i64())
        .or_else(|| body["code"].as_str().and_then(|s| s.trim().parse::<i64>().ok()));
    let raw_message = gateway::error_message(body)
        .unwrap_or_else(|| "JoyCode 上游请求未成功".to_string());
    let status = if (400..600).contains(&status) { status } else { 502 };

    // 灰度/模型访问受限：不是登录过期，不轮换凭证，按 403 Fatal 原样透出上游原因。
    if gateway::is_gray_denied(body) {
        let message = if raw_message.contains(gateway::GRAY_ACCESS_DENIED) {
            format!("JoyCode 模型访问受限：{raw_message}")
        } else {
            format!("JoyCode 模型访问受限（{}）：{raw_message}", gateway::GRAY_ACCESS_DENIED)
        };
        return json!({ "kind": "fatal", "status": 403, "message": message, "reset_at": null, "upstream_code": upstream_code });
    }
    // 仅 401 视为登录态失效（普通 403 不代表 ptKey 过期）。
    if status == 401 || marker == "joycode_auth_expired" || upstream_code == Some(401) {
        return json!({
            "kind": "token_expired",
            "status": 401,
            "message": "JoyCode 登录凭证已失效（ptKey 无效或过期），请重新登录该账号",
            "reset_at": null,
            "upstream_code": upstream_code,
        });
    }
    if status == 429 || marker == "joycode_rate_limited" || upstream_code == Some(1051) {
        let reset_at = body["resetAt"].as_i64().or_else(|| body["reset_at"].as_i64());
        return json!({
            "kind": "quota_limited",
            "status": status.max(400),
            "message": raw_message,
            "reset_at": reset_at,
            "upstream_code": upstream_code,
        });
    }
    if matches!(marker, "content_filter" | "content_policy") || raw_message.contains("content_filter") {
        return json!({ "kind": "content_blocked", "status": status, "message": raw_message, "reset_at": null, "upstream_code": upstream_code });
    }
    json!({ "kind": "fatal", "status": status, "message": raw_message, "reset_at": null, "upstream_code": upstream_code })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_valid_class(v: &Value, expected_kind: &str, expected_status: u64) {
        assert_eq!(v["kind"], expected_kind, "unexpected class json: {v}");
        assert!(v["message"].as_str().is_some_and(|m| !m.is_empty()), "message required: {v}");
        if expected_kind != "token_expired" {
            assert_eq!(v["status"].as_u64(), Some(expected_status), "status mismatch: {v}");
        }
        assert!(v.get("retryable").is_none(), "ErrorClass has no retryable field: {v}");
    }

    #[test]
    fn classify_uses_closed_host_enum_variants() {
        // 宿主把插件 Error 转成 detail 时，字符串 code 放在 providerCode，code 字段是数值 upstream_code 或 null。
        let host_detail = json!({
            "message": "访问受限，请联系管理员开通",
            "code": null,
            "providerCode": "AI_GRAY_ACCESS_DENIED",
            "upstreamCode": null,
        });
        let c = classify(403, &host_detail);
        assert_valid_class(&c, "fatal", 403);
        let msg = c["message"].as_str().unwrap();
        assert!(msg.contains("AI_GRAY_ACCESS_DENIED") && msg.contains("访问受限，请联系管理员开通"));

        // 原始上游错误体直接传入时也能识别
        let raw_gray = json!({"error": {"code": "AI_GRAY_ACCESS_DENIED", "message": "访问受限，请联系管理员开通"}});
        assert_valid_class(&classify(403, &raw_gray), "fatal", 403);

        // 普通 403 不当作登录失效，也不报 unsupported
        let ordinary_403 = json!({"message": "无权限使用此模型", "providerCode": "empty_response"});
        assert_valid_class(&classify(403, &ordinary_403), "fatal", 403);

        // 401 / joycode_auth_expired
        assert_valid_class(&classify(401, &json!({"message": "unauthorized"})), "token_expired", 401);
        assert_valid_class(&classify(401, &json!({"message": "过期", "providerCode": "joycode_auth_expired"})), "token_expired", 401);

        // 429 / 1051 限流
        let rl = classify(429, &json!({"message": "请求过于频繁", "code": 1051, "resetAt": 1798190000000i64}));
        assert_valid_class(&rl, "quota_limited", 429);
        assert_eq!(rl["reset_at"].as_i64(), Some(1798190000000i64));
        assert_valid_class(&classify(403, &json!({"message": "额度限流", "providerCode": "joycode_rate_limited"})), "quota_limited", 403);

        // 内容审核与通用错误
        assert_valid_class(&classify(400, &json!({"error": {"code": "content_filter", "message": "blocked"}})), "content_blocked", 400);
        assert_valid_class(&classify(502, &json!({"message": "bad gateway"})), "fatal", 502);
        assert_valid_class(&classify(200, &json!({})), "fatal", 502);
    }
}

/// 当 SSE 响应头已经发给客户端后发生错误，把结构化错误写进流再结束。
pub fn event(error: &Error) -> Value {
    let mut code = error.code.clone().unwrap_or_else(|| "joycode_upstream_error".to_string());
    if code.is_empty() { code = "joycode_upstream_error".to_string(); }
    json!({ "error": { "message": error.message, "type": "upstream_error", "code": code } })
}
