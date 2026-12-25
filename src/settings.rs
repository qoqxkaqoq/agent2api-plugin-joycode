use agent2api_wasm_sdk::{json, Value};

pub const DEFAULT_SIGN_KEY: &str = "0691a3f0b37b4a85aeb63ad0fc7db3ed";
pub const DEFAULT_IDE_VERSION: &str = "0.7.0";

fn string_setting(key: &str, fallback: &str) -> String {
    agent2api_wasm_sdk::host("settings.get", json!({ "key": key }))
        .ok()
        .and_then(|value| value.as_str().map(str::trim).map(str::to_string))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

pub fn sign_key() -> String {
    string_setting("signKey", DEFAULT_SIGN_KEY)
}

pub fn ide_version() -> String {
    string_setting("ideVersion", DEFAULT_IDE_VERSION)
}

pub fn flatten() -> bool {
    agent2api_wasm_sdk::host("settings.get", json!({ "key": "flatten" }))
        .ok()
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

pub fn schema() -> Value {
    json!({
        "version": 1,
        "title": "JoyCode",
        "description": "彩网关公开客户端标识与请求兼容设置；仅影响本插件，不扩大网络权限。",
        "runtime_overrides": false,
        "fields": [
            {
                "key": "ideVersion",
                "label": "IDE 版本请求头",
                "description": "X-JoyCode-IDE-Version 请求头的值；上游升级校验版本时可在不改代码的情况下调整。",
                "type": "string",
                "default": DEFAULT_IDE_VERSION,
                "trim": true,
                "empty_is_default": true,
                "max_length": 40,
                "pattern": "^[A-Za-z0-9._-]+$"
            },
            {
                "key": "signKey",
                "label": "彩网关签名 Key",
                "description": "内嵌在官方客户端中的公开协议常量（非账号密钥）；官方轮换签名常量后在此覆盖。",
                "type": "string",
                "default": DEFAULT_SIGN_KEY,
                "trim": true,
                "empty_is_default": true,
                "min_length": 16,
                "max_length": 128
            },
            {
                "key": "flatten",
                "label": "压平 Chat 多轮消息（兼容回退）",
                "description": "仅在上游拒绝多轮/工具调用正文时开启；会把 Chat 消息压成 system + 单条 user prompt 并丢弃工具，正常情况保持关闭。",
                "type": "boolean",
                "default": false
            }
        ]
    })
}
