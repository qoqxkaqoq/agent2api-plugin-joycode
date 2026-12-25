//! JoyCode 在线模型目录（joycode_modelList）与积分倍率（plugin_config: billingRate）。
//! 同时维护模型 ID -> 上游协议（chat / responses / anthropic）与思考开关的按账号映射，供 conversation 使用。

use agent2api_wasm_sdk::{json, state::{self, Scope}, Error, Result, Value};
use std::collections::BTreeMap;

use crate::{account, gateway};

const META_KEY: &str = "joycode_model_meta";
const META_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const KNOWN_EFFORTS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

// 与 magpie 插件一致：只有目录平台窗口和实测上限都支持时才上调的保守 context 值。
const VERIFIED_CONTEXT_LIMITS: [(&str, i64); 5] = [
    ("GPT-6 Astra", 900_000),
    ("GPT-6.1 Sol", 900_000),
    ("GLM-5.3", 900_000),
    ("DeepSeek-V4.1-Flash", 1_000_000),
    ("DeepSeek-V4.1-Flash-1017-agent", 500_000),
];

fn model_entry(id: &str, name: &str, ctx: i64, out: i64, tools: bool, images: bool, reasoning: bool, levels: Vec<String>, default_level: Option<String>) -> Value {
    let mut m = json!({
        "id": id,
        "name": name,
        "maxInputTokens": ctx,
        "maxOutputTokens": out,
        "context_length": ctx,
        "supportsToolCall": tools,
        "supportsImages": images,
        "supportsReasoning": reasoning,
    });
    if !levels.is_empty() {
        m["reasoningLevels"] = json!(levels);
        if let Some(dl) = default_level {
            m["reasoningDefaultLevel"] = json!(dl);
        }
    }
    m
}

pub fn fallback_models() -> Vec<Value> {
    [
        ("JoyAI-Code-1.6", "JoyAI Code 1.6", true, false),
        ("GLM-5.3-agent", "GLM-5.3", true, true),
        ("Kimi-K2.6-agent", "Kimi K2.6", true, true),
        ("MiniMax-M3-agent", "MiniMax M3", true, true),
        ("Doubao-Seed-2.0-pro-agent", "Doubao Seed 2.0 Pro", true, true),
    ]
    .iter()
    .map(|(id, name, tools, reasoning)| model_entry(id, name, 200_000, 64_000, *tools, false, *reasoning, Vec::new(), None))
    .collect()
}

pub fn ext_json(model: &Value) -> Value {
    match model.get("extJson") {
        Some(Value::Object(map)) => Value::Object(map.clone()),
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

pub fn adapter_protocol(model: &Value) -> &'static str {
    let ext = ext_json(model);
    let t = ext["adapterType"].as_str().or_else(|| model["adapterType"].as_str()).unwrap_or("");
    match t {
        "anthropic" => "anthropic",
        "openai-response" | "openai-responses" | "responses" => "responses",
        _ => "chat",
    }
}

fn is_catalogue_model(model: &Value) -> bool {
    let id_ok = model["chatApiModel"].as_str().is_some_and(|s| !s.trim().is_empty());
    let visible = model["hidden"] != json!(true) && model["isHidden"] != json!(true);
    let kind_ok = match model["modelFunctionType"].as_str() {
        None => true,
        Some(t) => matches!(t, "ALL" | "chat" | "agent"),
    };
    id_ok && visible && kind_ok
}

fn efforts_of(reasoning: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(arr) = reasoning["efforts"].as_array() {
        for item in arr {
            if let Some(v) = item["value"].as_str() {
                if KNOWN_EFFORTS.contains(&v) && !out.contains(&v.to_string()) {
                    out.push(v.to_string());
                }
            }
        }
    }
    if reasoning["toggle"] == json!(true) && reasoning["sendThinking"] == json!(true) && !out.is_empty() && !out.contains(&"none".to_string()) {
        out.insert(0, "none".to_string());
    }
    out
}

fn context_limit(model: &Value, base: i64) -> i64 {
    let id = model["chatApiModel"].as_str().unwrap_or("");
    let verified = VERIFIED_CONTEXT_LIMITS.iter().find(|(k, _)| *k == id).map(|(_, v)| *v);
    let dir = ext_json(model)["contextWindowByPlatform"]["JoyCode Desktop"].as_i64();
    match (verified, dir) {
        (Some(limit), Some(d)) if base > 0 && d > base => {
            let conservative = (d.min(limit) / 100_000) * 100_000;
            base.max(conservative)
        }
        _ => base,
    }
}

fn multiplier(value: &Value) -> Option<f64> {
    if let Some(n) = value.as_f64() {
        return if n.is_finite() && n >= 0.0 { Some(n) } else { None };
    }
    let s = value.as_str()?.trim();
    let cleaned = s.strip_suffix(['x', 'X', '×']).unwrap_or(s).trim();
    cleaned.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0)
}

fn billing_scene(value: &Value, depth: usize) -> Option<Value> {
    if !value.is_object() || depth > 5 { return None; }
    if value["billingRate"].is_object() || value["billingRates"].is_array() {
        return Some(value.clone());
    }
    for key in ["data", "result", "config", "content", "value"] {
        if let Some(found) = billing_scene(&value[key], depth + 1) {
            return Some(found);
        }
    }
    None
}

pub fn build_from_catalogue(catalogue: &[Value], pricing: Option<&Value>, tenant: &str) -> (Vec<Value>, Value) {
    let scene = pricing.and_then(|p| billing_scene(p, 0));
    let tenant_trim = tenant.trim();
    let excluded = scene.as_ref().and_then(|s| s["excludeTenants"].as_array()).is_some_and(|arr| {
        arr.iter().filter_map(Value::as_str).any(|t| t.trim() == tenant_trim)
    });
    let mut rates: BTreeMap<String, f64> = BTreeMap::new();
    if !tenant_trim.is_empty() && !excluded {
        if let Some(rows) = scene.as_ref().and_then(|s| s["billingRates"].as_array()) {
            for row in rows {
                if let (Some(model_id), Some(rate)) = (row["chatApiModel"].as_str(), multiplier(&row["billingRate"])) {
                    rates.insert(model_id.to_string(), rate);
                }
            }
        }
    }

    let mut list = Vec::new();
    let mut meta_map = serde_json::Map::new();
    for model in catalogue {
        if !is_catalogue_model(model) { continue; }
        let id = model["chatApiModel"].as_str().unwrap_or("").to_string();
        let name = model["label"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or(&id).to_string();
        let features: Vec<&str> = model["features"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let tools = features.contains(&"function_call");
        let image = features.contains(&"vision");
        let base_ctx = model["maxTotalTokens"].as_i64().filter(|v| *v > 0).unwrap_or(200_000);
        let ctx = context_limit(model, base_ctx);
        let out = model["respMaxTokens"].as_i64().filter(|v| *v > 0).unwrap_or(64_000);
        let ext = ext_json(model);
        let protocol = adapter_protocol(model);
        let reasoning_obj = if ext["reasoning"].is_object() { ext["reasoning"].clone() } else { Value::Null };
        let levels = efforts_of(&reasoning_obj);
        let default_level = reasoning_obj["defaultEffort"].as_str()
            .filter(|d| levels.iter().any(|l| l == d))
            .map(str::to_string);
        let mut entry = model_entry(&id, &name, ctx, out, tools, image, !levels.is_empty(), levels, default_level);
        let rate = multiplier(&model["billingRate"]).or_else(|| rates.get(&id).copied());
        if let Some(r) = rate {
            entry["billingRate"] = json!(r);
            if r == 0.0 { entry["free"] = json!(true); }
        }
        list.push(entry);
        meta_map.insert(id, json!({
            "protocol": protocol,
            "reasoning": reasoning_obj,
        }));
    }
    (list, Value::Object(meta_map))
}

fn read_meta_cache() -> Option<Value> {
    state::get(Scope::Account, META_KEY, 1).ok()
        .filter(|s| s.compatible && s.value.is_object())
        .map(|s| s.value)
}

fn write_meta_cache(value: Value) {
    if let Ok(snapshot) = state::get(Scope::Account, META_KEY, 1) {
        if snapshot.compatible {
            let _ = state::compare_exchange(Scope::Account, META_KEY, 1, snapshot.revision, value, META_TTL_MS);
        }
    }
}

fn fetch_catalogue(secret: &Value) -> Result<Vec<Value>> {
    let key = account::pt_key(secret)?;
    let data = gateway::post_data(&key, &account::tenant_of(secret), &account::login_type_of(secret), "joycode_modelList", &json!({}), 15_000)?;
    data.as_array().cloned().ok_or_else(|| Error::http(502, "JoyCode 模型目录格式无效"))
}

pub fn list() -> Result<Value> {
    let cached = state_or_catalog_cached();
    if cached["models"].as_array().is_some_and(|a| !a.is_empty()) && cached["meta"].is_object() {
        Ok(json!({ "models": cached["models"], "meta": cached["meta"] }))
    } else {
        Ok(json!({ "models": fallback_models(), "meta": { "remote": false, "refreshed_at": 0 } }))
    }
}

fn state_or_catalog_cached() -> Value {
    agent2api_wasm_sdk::catalog::cached().unwrap_or(Value::Null)
}

pub fn refresh(_params: &Value) -> Result<Value> {
    let secret = match account::current_secret() {
        Ok(s) => s,
        Err(error) => return Ok(json!({ "refreshed": false, "count": 0, "message": error.message })),
    };
    let catalogue = match fetch_catalogue(&secret) {
        Ok(rows) if !rows.is_empty() => rows,
        Ok(_) => return Ok(agent2api_wasm_sdk::catalog::failed("JoyCode 返回了空模型目录，已保留原目录")),
        Err(error) if error.status == Some(401) => return Err(error),
        Err(error) => return Ok(agent2api_wasm_sdk::catalog::failed(&error.message)),
    };
    let pricing = gateway::post_data(
        &account::pt_key(&secret)?,
        &account::tenant_of(&secret),
        &account::login_type_of(&secret),
        "plugin_config",
        &json!({ "sceneType": "billingRate" }),
        15_000,
    ).ok();
    let (models, meta_map) = build_from_catalogue(&catalogue, pricing.as_ref(), &account::tenant_of(&secret));
    write_meta_cache(json!({ "models": meta_map }));
    Ok(agent2api_wasm_sdk::catalog::refreshed(models))
}

/// 查询某个模型的上游协议与思考参数配置；缓存缺失时惰性拉取一次在线目录。
pub fn model_meta(model_id: &str) -> Value {
    if let Some(cached) = read_meta_cache() {
        if cached["models"][model_id].is_object() {
            return cached["models"][model_id].clone();
        }
    }
    if let Ok(secret) = account::current_secret() {
        if let Ok(rows) = fetch_catalogue(&secret) {
            let (_, map) = build_from_catalogue(&rows, None, &account::tenant_of(&secret));
            if map.get(model_id).is_some_and(Value::is_object) {
                let mut models_obj = read_meta_cache()
                    .and_then(|c| c.get("models").and_then(Value::as_object).cloned())
                    .unwrap_or_default();
                if let Some(incoming) = map.as_object() {
                    for (k, v) in incoming { models_obj.insert(k.clone(), v.clone()); }
                }
                write_meta_cache(json!({ "models": models_obj }));
                if let Some(found) = models_obj.get(model_id) {
                    return found.clone();
                }
            }
        }
    }
    json!({ "protocol": "chat" })
}
