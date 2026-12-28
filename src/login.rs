//! 浏览器登录：使用 Agent2API 托管回环登录（login.managed.v1 + login.loopback.v1）。
//! 主程序在网关本机 127.0.0.1 随机高位端口开启真实监听器，负责给浏览器回官方成功页，
//! 并自动调用本插件的 login.callback 交付完整回调 URL（material = { "url": ... }）。
//! 同时开启 manualCallback，界面保留手动粘贴回调链接作为备用通道。
//! 凭据导入（methodIndex=1）走 account.normalize 手工表单。

use agent2api_wasm_sdk::{
    json,
    login::managed,
    state::{self, Scope},
    Error, Result, Value,
};
use base64::Engine;
use sha2::{Digest, Sha256};

use crate::account;

const PROFILE_ID: &str = "joycode.web.v1";
const STATE_KEY: &str = "joycode_managed_login";
const STATE_SCHEMA: u32 = 1;
const STATE_TTL_MS: i64 = 10 * 60 * 1000;

fn random_hex(length: usize) -> Result<String> {
    let value = agent2api_wasm_sdk::host("random.bytes", json!({ "length": length }))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value.as_str().unwrap_or(""))
        .map_err(|_| Error::new("宿主随机数返回格式无效"))?;
    if bytes.len() != length {
        return Err(Error::new("宿主随机数长度无效"));
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn methods(locale: &str) -> Value {
    let en = locale == "en";
    let pt_inst = if en {
        "Paste your JoyCode ptKey, the full content of %USERPROFILE%\\.joycode\\auth.json, or a login callback URL. Optionally specify tenant and loginType (defaults to PIN_JD_CLOUD)."
    } else {
        "支持直接粘贴 ptKey、%USERPROFILE%\\.joycode\\auth.json 文件的完整内容（自动提取 tokens.access_token），或粘贴登录后的回调链接。tenant 企业租户名可留空，loginType 默认 PIN_JD_CLOUD。"
    };
    json!({
        "methods": [
            {
                "methodIndex": 0,
                "type": "oauth",
                "label": if en { "Browser sign-in (JD account)" } else { "浏览器登录（京东账号）" },
                "instructions": if en {
                    "Sign in with your JD account on the official JoyCode page. The callback to 127.0.0.1 is received automatically; you can also paste the callback URL manually."
                } else {
                    "自动打开 JoyCode 官方登录页，登录后自动完成回调（支持扫码）；若浏览器未能自动跳转，也可在面板中手动粘贴回调链接。"
                },
                "prompts": []
            },
            {
                "methodIndex": 1,
                "type": "api",
                "label": if en { "Paste JoyCode ptKey / auth.json" } else { "粘贴 JoyCode ptKey / auth.json" },
                "instructions": pt_inst,
                "file": { "field": "token", "accept": ".json,.txt", "maxBytes": 262144, "binary": false },
                "prompts": [
                    { "key": "token", "type": "text", "label": if en { "ptKey or auth.json" } else { "ptKey 或 auth.json 内容" }, "secret": true },
                    { "key": "tenant", "type": "text", "label": if en { "Tenant (optional)" } else { "Tenant 企业租户名（个人账号留空）" }, "optional": true },
                    { "key": "loginType", "type": "text", "label": if en { "loginType (default PIN_JD_CLOUD)" } else { "loginType（默认 PIN_JD_CLOUD）" }, "optional": true }
                ]
            }
        ]
    })
}

pub fn start(params: &Value) -> Result<Value> {
    let context = managed::context()?;
    let _ = params; // methodIndex 已校验由宿主托管路由限定为 0

    // 向主程序申请本机回环监听器（由宿主进程持有，不占用插件沙箱端口）。
    let lease = managed::open_loopback(PROFILE_ID, &context.interaction)?;
    let callback_parsed = url::Url::parse(&lease.callback_url)
        .map_err(|_| Error::new("宿主返回的回调地址格式无效"))?;
    let port = callback_parsed.port().unwrap_or(0);
    if port == 0 {
        return Err(Error::new("宿主返回的回调端口无效"));
    }

    // JoyCode 官方非标准 OAuth：通过 authPort + authKey 回调 pt_key，不做 redirect_uri/state。
    let auth_key = random_hex(24)?;
    let login_url = format!(
        "https://joycode.jd.com/login/?ideAppName=JoyCode&fromIde=ide&redirect=0&authPort={port}&authKey={auth_key}"
    );

    // 保存本次 authKey 供回调核对（state.v1 登录域）。
    let snapshot = state::get(Scope::Login, STATE_KEY, STATE_SCHEMA)?;
    if snapshot.compatible {
        let saved = json!({ "flow": context.flow, "authKey": auth_key });
        let _ = state::compare_exchange(Scope::Login, STATE_KEY, STATE_SCHEMA, snapshot.revision, saved, STATE_TTL_MS);
    }

    managed::publish_browser(
        &context.interaction,
        "JoyCode 浏览器登录",
        "请在打开的 JoyCode 页面完成京东账号登录（可扫码）。登录成功后会自动回到 Agent2API；若未能自动返回，可手动粘贴浏览器地址栏的完整链接。",
        &login_url,
        &lease.lease_id,
    )?;

    // 托管契约：login.start 必须返回本任务的 flow 字符串且已调用过 login.step.publish。
    Ok(json!({ "flow": context.flow }))
}

pub fn callback(_params: &Value) -> Result<Value> {
    // 托管契约：Action::Callback 必须消费一次可信输入材料（take_input）。
    let material = managed::take_input()?;
    let raw_url = material["url"].as_str().unwrap_or("").trim().to_string();
    if raw_url.is_empty() || raw_url.len() > 32 * 1024 {
        return Ok(json!({ "state": "failed", "message": "回调材料为空或长度异常，请重新登录" }));
    }

    let context = managed::context()?;
    let parsed = match url::Url::parse(&raw_url) {
        Ok(u) => u,
        Err(_) => return Ok(json!({ "state": "failed", "message": "回调地址格式无效，请复制完整的浏览器回调链接" })),
    };
    let mut got_key = String::new();
    let mut got_auth_key = String::new();
    let mut got_tenant = String::new();
    let mut got_login_type = String::new();
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "pt_key" | "ptKey" => if got_key.is_empty() { got_key = v.trim().to_string() },
            "authKey" => if got_auth_key.is_empty() { got_auth_key = v.trim().to_string() },
            "tenant" => if got_tenant.is_empty() { got_tenant = v.trim().to_string() },
            "loginType" | "login_type" => if got_login_type.is_empty() { got_login_type = v.trim().to_string() },
            _ => {}
        }
    }

    // 核对 authKey（若本流程存有记录）：防止别的会话链接被误用。
    if let Ok(snapshot) = state::get(Scope::Login, STATE_KEY, STATE_SCHEMA) {
        if snapshot.compatible
            && snapshot.value["flow"] == context.flow
            && !snapshot.value["authKey"].as_str().unwrap_or("").is_empty()
            && !got_auth_key.is_empty()
        {
            if snapshot.value["authKey"].as_str().unwrap_or("") != got_auth_key {
                return Ok(json!({ "state": "failed", "message": "回调链接与本次登录会话不匹配（authKey 不一致），请重新点击浏览器登录" }));
            }
        }
        if snapshot.compatible {
            let _ = state::compare_exchange(Scope::Login, STATE_KEY, STATE_SCHEMA, snapshot.revision, Value::Null, 1000);
        }
    }

    if got_key.is_empty() {
        return Ok(json!({ "state": "failed", "message": "回调地址中未找到 pt_key，请确认登录已完成后再试" }));
    }
    if got_login_type.is_empty() {
        got_login_type = "PIN_JD_CLOUD".to_string();
    }

    let id_hex: String = Sha256::digest(format!("{got_key}|{got_tenant}").as_bytes())[..8]
        .iter().map(|b| format!("{b:02x}")).collect();
    let mut secret = json!({
        "id": format!("joycode-{id_hex}"),
        "ptKey": got_key,
        "tenant": got_tenant,
        "loginType": got_login_type,
        "erp": "",
    });

    match account::enrich_and_verify(secret.clone(), true) {
        Ok(enriched) => secret = enriched,
        Err(error) => return Ok(json!({ "state": "failed", "message": error.message })),
    }

    // 官方行为：登录成功后立即发一次 points_grant 领取当日积分（失败静默）。
    if crate::settings::points_grant_enabled() {
        crate::gateway::grant_points(
            &account::pt_key(&secret).unwrap_or_default(),
            &account::tenant_of(&secret),
            &account::login_type_of(&secret),
        );
    }

    Ok(json!({ "state": "done", "account": account::normalized_account(secret) }))
}

pub fn poll(_params: &Value) -> Result<Value> {
    Ok(json!({ "state": "pending", "hint": "请在浏览器完成 JoyCode 登录，成功后自动返回" }))
}

pub fn cancel(_params: &Value) -> Result<Value> {
    if let Ok(snapshot) = state::get(Scope::Login, STATE_KEY, STATE_SCHEMA) {
        if snapshot.compatible {
            let _ = state::compare_exchange(Scope::Login, STATE_KEY, STATE_SCHEMA, snapshot.revision, Value::Null, 1000);
        }
    }
    Ok(Value::Null)
}
