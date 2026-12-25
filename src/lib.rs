//! JoyCode（京东云 JoyCoder 模型额度，彩网关 api-ai.jd.com）的 Agent2API 独立 WASM 插件。
//! 协议适配参考 magpie-community/plugins 的 packages/joycode 与官方 JoyCode 客户端，
//! 沙箱内只通过宿主的 http / chat.stream / protocol.convert / state / login 等受控能力工作。

mod account;
mod chat;
mod errors;
mod gateway;
mod login;
mod models;
mod settings;
mod sse;
mod usage;

use agent2api_wasm_sdk::{self as sdk, error_rules::{attach, class}, json, Error, Result, Value};

sdk::export_provider!(handle);

fn metadata() -> Value {
    let meta = json!({
        "id": "joycode",
        "label": "JoyCode",
        "order": 50,
        "capabilities": {
            "chat": true,
            "stateful": false,
            "refresh": false,
            "model_refresh": true,
            "usage": true,
            "checkin": false,
            "claims": false,
            "web_login": true,
            "sse_model_rewrite": true,
            "sse_strip_newline_chunks": false,
            "anonymous_default_session": false,
            "system_proxy_when_unset": false,
            "refresh_uses_account": true,
            "supports_default_model": false,
            "env_credentials": false
        },
        "login_methods": [
            {
                "kind": "browser",
                "button": "浏览器登录",
                "hint": "在 JoyCode 官方登录页完成京东账号登录后，粘贴回调链接完成绑定"
            },
            {
                "kind": "token",
                "label": "ptKey",
                "placeholder": "粘贴 JoyCode ptKey 或 auth.json 内容",
                "extra_fields": []
            }
        ],
        "account_features": {
            "identifier": ["userId"],
            "long_lived": true,
            "usage": true,
            "credit_detail": true
        },
        "default_models": models::fallback_models(),
        "settings_schema": settings::schema(),
        "settings_group": { "label": "JoyCode" }
    });
    attach(
        meta,
        vec![
            class("rate_limit", &[429], &["1051"]),
            class("auth", &[401], &["401", "joycode_auth_expired"]),
            // 403 权限拒绝（含套餐模型未开通、普通 403）不能误标为登录失效。
            class("unsupported", &[403], &[]),
            class("bad_request", &[400, 413, 422], &["context_length_exceeded"]),
        ],
        vec![],
    )
}

fn handle(method: &str, params: Value) -> Result<Value> {
    match method {
        "init" => Ok(json!([metadata()])),
        "ping" => Ok(json!(true)),
        "shutdown" => Ok(Value::Null),
        "provider.info" => Ok(metadata()),
        "account.normalize" => account::normalize(&params),
        "account.view" => Ok(account::view(&params["secret"])),
        "account.identity" => Ok(json!(account::identity(&params["secret"])?)),
        // 宿主 ensure_access_token / refresh_access_token 强制要求返回字符串（ptKey 本身）。
        "token.ensure" | "token.refresh" => {
            let record = sdk::account()?;
            Ok(json!(account::pt_key(&record["secret"])?))
        }
        "token.expiring" => Ok(json!(false)),
        "models.list" => models::list(),
        "models.refresh" => models::refresh(&params),
        "usage.query" => usage::query(),
        "login.start" => login::start(&params),
        "login.callback" => login::callback(&params),
        "login.poll" => login::poll(&params),
        "login.cancel" => login::cancel(&params),
        "conversation" => {
            chat::forward(params)?;
            Ok(Value::Null)
        }
        "classify" => Ok(errors::classify(
            params["status"].as_u64().and_then(|n| u16::try_from(n).ok()).unwrap_or(502),
            &params["body"],
        )),
        "is_error_response" => Ok(json!(errors::is_error_response(&params))),
        "error.policy" => Ok(json!({ "stop": false })),
        "retry.decision" => Ok(json!({ "action": "default" })),
        "retry_advice" => Ok(Value::Null),
        "cooldown_models" => Ok(json!({ "models": [] })),
        "reasoning_patch" => Ok(json!({ "action": "skip", "reason": "保留 JoyCode 思考参数与历史思考内容" })),
        "refusal_markers" => Ok(json!({ "finishes": [], "markers": [] })),
        "images.capabilities" => Ok(json!({ "generation": false, "editing": false })),
        "admin.action" => match params["action"].as_str() {
            Some("auth.methods") => Ok(login::methods(
                params["payload"]["locale"].as_str().unwrap_or("zh-CN"),
            )),
            Some("quota.sources") => Ok(json!([])),
            _ => Err(Error::unsupported()),
        },
        _ => Err(Error::unsupported()),
    }
}
