use agent2api_wasm_sdk::{json, Value};

pub const DEFAULT_SIGN_KEY: &str = "0691a3f0b37b4a85aeb63ad0fc7db3ed";
/// 对照官方桌面客户端 0.8.20（main.js `su` 语义：请求体 clientVersion / points_grant 的 X-JoyCode-IDE-Version）。
pub const DEFAULT_CLIENT_VERSION: &str = "0.8.20";
/// 官方 osName 形如 `${process.platform} ${process.arch} ${os.release()}`；取 Windows 桌面常见值。
pub const DEFAULT_OS_NAME: &str = "win32 x64 10.0.26100";
/// log_history 的 computerName 默认值（官方取 os.hostname()）。
pub const DEFAULT_COMPUTER_NAME: &str = "DESKTOP-JOYCODE";

fn string_setting(key: &str, fallback: &str) -> String {
    agent2api_wasm_sdk::host("settings.get", json!({ "key": key }))
        .ok()
        .and_then(|value| value.as_str().map(str::trim).map(str::to_string))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

fn bool_setting(key: &str, fallback: bool) -> bool {
    agent2api_wasm_sdk::host("settings.get", json!({ "key": key }))
        .ok()
        .and_then(|value| value.as_bool())
        .unwrap_or(fallback)
}

pub fn sign_key() -> String {
    string_setting("signKey", DEFAULT_SIGN_KEY)
}

/// 官方桌面客户端版本：请求体 `clientVersion`（semver.coerce 后的值）与
/// points_grant 的 `X-JoyCode-IDE-Version` 头共用。
pub fn client_version() -> String {
    coerce_semver(&string_setting("clientVersion", DEFAULT_CLIENT_VERSION))
}

/// 官方 `y1t`: semver.coerce(version)?.version ?? "0.0.0"——提取主版本段。
pub fn coerce_semver(raw: &str) -> String {
    let digits: Vec<&str> = raw
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .filter(|s| !s.is_empty())
        .collect();
    let joined = digits.join(".");
    let mut parts: Vec<String> = Vec::new();
    let mut count = 0;
    for part in joined.split('.') {
        if count == 3 || part.is_empty() {
            break;
        }
        parts.push(part.to_string());
        count += 1;
    }
    if !parts.is_empty() && parts.iter().all(|p| p.chars().all(|c| c.is_ascii_digit())) {
        while parts.len() < 3 {
            parts.push("0".to_string());
        }
        parts.join(".")
    } else {
        "0.0.0".to_string()
    }
}

/// 请求体 `osName`：`${platform} ${arch} ${release()}`（官方截断 128 字符）。
pub fn os_name() -> String {
    let raw = string_setting("osName", DEFAULT_OS_NAME);
    raw.chars().take(128).collect()
}

/// 官方桌面每次对话注入的 client 常量（main.js `su`）。
pub const DESKTOP_CLIENT: &str = "JoyCode Desktop";

/// log_history 的 computerName（官方取 os.hostname()）。
pub fn computer_name() -> String {
    let raw = string_setting("computerName", DEFAULT_COMPUTER_NAME);
    raw.chars().take(128).collect()
}

/// 登录时 + 每天第一条消息各发一次 points_grant（官方每日积分发放，按天去重）。
pub fn points_grant_enabled() -> bool {
    bool_setting("pointsGrant", true)
}

/// 逐动作 log_history 上报（发送问题内容与主机名到京东侧，默认关闭）。
pub fn log_history_enabled() -> bool {
    bool_setting("logHistory", false)
}

pub fn flatten() -> bool {
    bool_setting("flatten", false)
}

pub fn schema() -> Value {
    json!({
        "version": 1,
        "title": "JoyCode",
        "description": "彩网关公开客户端标识与请求兼容设置；仅影响本插件，不扩大网络权限。",
        "runtime_overrides": false,
        "fields": [
            {
                "key": "clientVersion",
                "label": "官方客户端版本",
                "description": "对齐官方桌面客户端：注入请求体 clientVersion，并作为每日积分 points_grant 的 X-JoyCode-IDE-Version。",
                "type": "string",
                "default": DEFAULT_CLIENT_VERSION,
                "trim": true,
                "empty_is_default": true,
                "max_length": 40,
                "pattern": "^[A-Za-z0-9._-]+$"
            },
            {
                "key": "osName",
                "label": "客户端 osName",
                "description": "请求体 osName 字段（官方取 `${platform} ${arch} ${release}`，如 win32 x64 10.0.26100）。",
                "type": "string",
                "default": DEFAULT_OS_NAME,
                "trim": true,
                "empty_is_default": true,
                "max_length": 128
            },
            {
                "key": "pointsGrant",
                "label": "每日积分发放（points_grant）",
                "description": "登录后与每天第一条消息时按官方客户端形态调用 points_grant 领取每日积分；按账号按天去重。",
                "type": "boolean",
                "default": true
            },
            {
                "key": "logHistory",
                "label": "逐动作上报（log_history）",
                "description": "按官方客户端形态逐条上报 log_history（会发送对话问题内容与主机名到京东侧，出于隐私默认关闭）。",
                "type": "boolean",
                "default": false
            },
            {
                "key": "computerName",
                "label": "上报主机名（log_history）",
                "description": "仅 log_history 上报使用（官方取 os.hostname()）；逐动作上报开启时才会发送。",
                "type": "string",
                "default": DEFAULT_COMPUTER_NAME,
                "trim": true,
                "empty_is_default": true,
                "max_length": 128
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coerce_semver_matches_official_y1t() {
        assert_eq!(coerce_semver("0.8.20"), "0.8.20");
        assert_eq!(coerce_semver("v0.8.20"), "0.8.20");
        assert_eq!(coerce_semver("0.8"), "0.8.0");
        assert_eq!(coerce_semver("1"), "1.0.0");
        assert_eq!(coerce_semver("garbage"), "0.0.0");
        assert_eq!(coerce_semver(""), "0.0.0");
    }
}
