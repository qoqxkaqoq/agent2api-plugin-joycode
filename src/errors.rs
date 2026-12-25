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

pub fn classify(status: u16, body: &Value) -> Value {
    let kind = if status == 401 || status == 403 && !gateway::is_gray_denied(body) {
        if status == 403 { "unsupported" } else { "auth" }
    } else if gateway::is_gray_denied(body) {
        "unsupported"
    } else if status == 429 || gateway::business_code(body) == Some(1051) {
        "rate_limit"
    } else if matches!(status, 400 | 413 | 422) {
        "bad_request"
    } else {
        "upstream"
    };
    let retryable = matches!(kind, "rate_limit" | "upstream");
    json!({ "kind": kind, "retryable": retryable })
}

/// 当 SSE 响应头已经发给客户端后发生错误，把结构化错误写进流再结束。
pub fn event(error: &Error) -> Value {
    let mut code = error.code.clone().unwrap_or_else(|| "joycode_upstream_error".to_string());
    if code.is_empty() { code = "joycode_upstream_error".to_string(); }
    json!({ "error": { "message": error.message, "type": "upstream_error", "code": code } })
}
