//! conversation 对话转发：
//! 宿主传入统一 OpenAI Chat 正文，本模块按模型目录 adapterType 选择 JoyCode 上游协议与 functionId，
//! 经宿主 protocol.convert.v1 转换请求/响应（非 chat 时），按官方桌面客户端 0.8.20（main.js g1t/a1t/I1e）
//! 注入 JoyCode 身份字段，还原额外 SSE 包裹层。

use agent2api_wasm_sdk::{
    self as sdk, http, protocol, protocol::Converter, sse::SseDecoder,
    json, Error, Result, Value,
};

use crate::{account, errors, gateway, models, settings, sse};

// GPT-6 Astra / 6.1 Sol 不支持 none；GPT-6 Sol / 5.6 Sol 保留 none 仅 minimal 需降级（同 magpie 实测表）。
const LOW_EFFORT_FALLBACKS: [(&str, &[&str]); 4] = [
    ("GPT-6 Astra", &["none", "minimal"]),
    ("GPT-6.1 Sol", &["none", "minimal"]),
    ("GPT-6 Sol", &["minimal"]),
    ("GPT-5.6 Sol", &["minimal"]),
];

struct Output {
    decoder: SseDecoder,
    started: bool,
    done: bool,
    finish: bool,
    pending: Vec<Value>,
    pending_bytes: usize,
}

impl Output {
    fn new() -> Self {
        Self {
            decoder: SseDecoder::default(),
            started: false,
            done: false,
            finish: false,
            pending: Vec::new(),
            pending_bytes: 0,
        }
    }

    fn push(&mut self, bytes: &[u8], model: &str) -> Result<()> {
        for data in self.decoder.push(bytes)? {
            if self.done { break; }
            self.push_data(&data, model)?;
        }
        Ok(())
    }

    fn push_data(&mut self, data: &str, model: &str) -> Result<()> {
        if self.done { return Ok(()); }
        if data.trim().is_empty() { return Ok(()); }
        if data.trim() == "[DONE]" {
            self.flush()?;
            if !self.finish {
                // 有些上游只发 [DONE] 未带 finish_reason，补一个正常 stop 收尾。
                sdk::stream_event(&json!({
                    "id": "chatcmpl-joycode",
                    "object": "chat.completion.chunk",
                    "created": 0,
                    "model": model,
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }]
                }))?;
            }
            sdk::stream_bytes(b"data: [DONE]\n\n")?;
            self.done = true;
            return Ok(());
        }
        let mut value: Value = serde_json::from_str(data)
            .map_err(|_| Error::http(502, "JoyCode SSE 事件不是有效 JSON"))?;
        if errors::failed(&value) {
            return Err(errors::failure(200, &value, "JoyCode"));
        }
        if let Some(choices) = value["choices"].as_array() {
            for choice in choices {
                if choice["finish_reason"].as_str().is_some_and(|s| !s.is_empty()) {
                    self.finish = true;
                }
            }
        }
        value["model"] = json!(model);
        if self.started {
            sdk::stream_event(&value)?;
        } else {
            self.pending_bytes = self.pending_bytes.saturating_add(data.len());
            if self.pending.len() >= 128 || self.pending_bytes > 1024 * 1024 {
                self.flush()?;
            } else {
                self.pending.push(value);
                if self.has_content(&self.pending.last().cloned().unwrap_or(Value::Null)) || self.finish {
                    self.flush()?;
                }
            }
        }
        Ok(())
    }

    fn has_content(&self, value: &Value) -> bool {
        value["choices"].as_array().is_some_and(|choices| choices.iter().any(|choice| {
            ["content", "reasoning_content", "reasoning"].iter().any(|k| choice["delta"][k].as_str().is_some_and(|s| !s.is_empty()))
                || choice["delta"]["tool_calls"].as_array().is_some_and(|t| !t.is_empty())
                || choice["finish_reason"].as_str().is_some_and(|s| !s.is_empty())
        }))
    }

    fn flush(&mut self) -> Result<()> {
        if !self.started {
            sdk::stream_head(200)?;
            self.started = true;
        }
        for event in self.pending.drain(..) {
            sdk::stream_event(&event)?;
        }
        self.pending_bytes = 0;
        Ok(())
    }

    fn finish_ok(&mut self, model: &str) -> Result<()> {
        if self.done { return Ok(()); }
        if !self.finish {
            self.flush()?;
            sdk::stream_event(&json!({
                "id": "chatcmpl-joycode",
                "object": "chat.completion.chunk",
                "created": 0,
                "model": model,
                "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }]
            }))?;
        }
        self.flush()?;
        sdk::stream_bytes(b"data: [DONE]\n\n")?;
        self.done = true;
        Ok(())
    }

    fn fail_stream(&self, error: &Error) {
        if self.started && !self.done {
            let _ = sdk::stream_event(&errors::event(error));
        }
    }
}

/// 按官方桌面客户端 g1t() 的赋值顺序，把身份字段注入对话正文顶层。
/// 官方取值来源：client/clientVersion 常量与 semver.coerce；loginType/tenant/erp/userId/orgFullName
/// 来自登录态；sessionId/deviceId 来自 client_metadata；conversationId/turnId 来自线程身份
/// （缺 turnId 时 randomUUID）；requestKind 默认 "turn"；autoModel 布尔。
/// 插件沙箱内没有官方 agent 运行时的 client_metadata / 工作区上下文：
/// sessionId/conversationId/turnId 用每请求 UUID，deviceId 用账号派生的稳定 UUID，
/// gitRepository/gitBranch/projectName 保持官方无工作区时的空串。
pub fn inject_desktop_identity(body: &mut Value, secret: &Value, id_info: &Value, pt_key: &str) {
    let login_type = account::login_type_of(secret);
    let raw_tenant = account::tenant_of(secret);
    let erp = secret["erp"].as_str().unwrap_or("").to_string();
    let os_name = settings::os_name();
    let session_id = gateway::uuid_v4().unwrap_or_default();
    let device_id = gateway::stable_device_uuid(pt_key);
    let conversation_id = gateway::uuid_v4().unwrap_or_default();
    let turn_id = gateway::uuid_v4().unwrap_or_default();
    body["client"] = json!(settings::DESKTOP_CLIENT);
    body["clientVersion"] = json!(settings::client_version());
    body["loginType"] = json!(login_type);
    body["tenant"] = json!(raw_tenant);
    body["erp"] = json!(erp);
    body["userId"] = id_info["userId"].clone();
    body["orgFullName"] = id_info["orgFullName"].clone();
    body["language"] = json!("UNKNOWN");
    body["sessionId"] = json!(session_id);
    body["gitRepository"] = json!("");
    body["gitBranch"] = json!("");
    body["projectName"] = json!("");
    body["osName"] = json!(os_name);
    body["deviceId"] = json!(device_id);
    body["client_metadata"] = json!({});
    body["conversationId"] = json!(conversation_id);
    body["turnId"] = json!(turn_id);
    body["requestKind"] = json!("turn");
    body["autoModel"] = json!(false);
}

/// 官方 log_history 的 chatQ 动作正文（Mrr()）：osName/ideaVersion/pluginVersion/computerName/
/// client/loginErp/user/userToken/projectName/actionType/question/时间戳等。
pub fn log_history_body(
    secret: &Value,
    id_info: &Value,
    question: &str,
    model: &str,
    conversation_id: &str,
    turn_id: &str,
    started_at_ms: i64,
    ended_at_ms: i64,
) -> Value {
    let version = settings::client_version();
    let hostname = settings::computer_name();
    json!({
        "osName": settings::os_name(),
        "ideaVersion": format!("joycode-desktop {version}"),
        "pluginVersion": format!("joycode-desktop-{version}"),
        "computerName": hostname,
        "computerDomain": "",
        "client": settings::DESKTOP_CLIENT,
        "loginErp": secret["erp"].as_str().unwrap_or(""),
        "user": id_info["userId"].clone(),
        "userToken": "",
        "projectName": "",
        "curFileName": Value::Null,
        "curFilePath": "",
        "actionType": "chatQ",
        "question": question.chars().take(500).collect::<String>(),
        "resultCodeLine": 0,
        "startTime": started_at_ms,
        "endTime": ended_at_ms,
        "consumeTime": (ended_at_ms - started_at_ms).max(0),
        "conversationId": conversation_id,
        "turnId": turn_id,
        "model": model,
    })
}

fn apply_chat_thinking(payload: &mut Value, reasoning: &Value) {
    if !reasoning.is_object() || payload.get("thinking").is_some_and(|v| !v.is_null()) { return; }
    let Some(effort) = payload["reasoning_effort"].as_str() else { return; };
    let toggle = reasoning["toggle"] == json!(true);
    let send = reasoning["sendThinking"] == json!(true);
    let allowed: Vec<&str> = reasoning["efforts"].as_array().map(|arr| {
        arr.iter().filter_map(|e| e["value"].as_str()).collect()
    }).unwrap_or_default();
    if effort == "none" && toggle {
        payload["thinking"] = json!({ "type": "disabled" });
        if let Some(map) = payload.as_object_mut() { map.remove("reasoning_effort"); }
    } else if effort != "none" && (send || allowed.contains(&effort)) {
        payload["thinking"] = json!({ "type": "enabled" });
    }
}

fn flatten_chat(payload: &Value) -> Value {
    let mut system_parts: Vec<String> = Vec::new();
    let mut turns: Vec<String> = Vec::new();
    if let Some(messages) = payload["messages"].as_array() {
        for m in messages {
            let role = m["role"].as_str().unwrap_or("");
            let content = match &m["content"] {
                Value::String(s) => s.clone(),
                Value::Array(parts) => parts.iter().map(|p| match p {
                    Value::String(s) => s.clone(),
                    Value::Object(_) if p["type"] == "text" => p["text"].as_str().unwrap_or("").to_string(),
                    Value::Object(_) if p["type"] == "image_url" => "[image omitted]".to_string(),
                    _ => String::new(),
                }).collect::<Vec<_>>().join(""),
                _ => String::new(),
            };
            if content.trim().is_empty() { continue; }
            match role {
                "system" | "developer" => system_parts.push(content.trim().to_string()),
                "user" => turns.push(format!("User: {content}")),
                "assistant" => turns.push(format!("Assistant: {content}")),
                "tool" => turns.push(format!("Tool result: {content}")),
                _ => {}
            }
        }
    }
    let system = system_parts.join("\n\n");
    let prompt = if turns.len() == 1 && turns[0].starts_with("User: ") {
        turns[0]["User: ".len()..].to_string()
    } else if turns.is_empty() {
        system.clone()
    } else {
        format!("{}\n\nAssistant:", turns.join("\n\n"))
    };
    let mut out = json!({
        "model": payload["model"],
        "messages": [
            { "role": "user", "content": prompt }
        ],
        "stream": payload["stream"] == json!(true),
    });
    if !system.is_empty() {
        out["messages"] = json!([
            { "role": "system", "content": system },
            { "role": "user", "content": prompt }
        ]);
    }
    if out["stream"] != json!(true) { out["max_tokens"] = json!(64000); }
    if payload.get("reasoning_effort").is_some() { out["reasoning_effort"] = payload["reasoning_effort"].clone(); }
    if payload.get("thinking").is_some() { out["thinking"] = payload["thinking"].clone(); }
    out
}

fn build_payload(original: &Value, model: &str, protocol_kind: &str, meta: &Value) -> Result<Value> {
    let mut payload = match protocol_kind {
        "anthropic" => protocol::request("anthropic", original, model)?,
        "responses" => protocol::request("responses", original, model)?,
        _ => {
            if settings::flatten() { flatten_chat(original) } else { original.clone() }
        }
    };
    if !payload.is_object() {
        return Err(Error::http(502, "JoyCode 协议转换结果不是 JSON 对象"));
    }
    payload["stream"] = json!(true);

    match protocol_kind {
        "chat" => apply_chat_thinking(&mut payload, &meta["reasoning"]),
        "anthropic" => {
            if payload.get("max_tokens").and_then(Value::as_i64).unwrap_or(0) <= 0 {
                payload["max_tokens"] = json!(64_000);
            }
        }
        "responses" => {
            if let Some(fallbacks) = LOW_EFFORT_FALLBACKS.iter().find(|(m, _)| *m == model) {
                if let Some(effort) = payload["reasoning"]["effort"].as_str() {
                    if fallbacks.1.contains(&effort) {
                        payload["reasoning"]["effort"] = json!("low");
                    }
                }
            }
            // store:false 重放的 rs_… reasoning id 会被 JoyCode 当作持久化条目查询而拒绝。
            if payload.get("store").and_then(Value::as_bool) != Some(true) {
                if let Some(input) = payload.get_mut("input").and_then(Value::as_array_mut) {
                    for item in input.iter_mut() {
                        if item["type"] == "reasoning" {
                            if let Some(obj) = item.as_object_mut() { obj.remove("id"); }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    Ok(payload)
}

enum Probed {
    Sse(http::Response, Vec<u8>),
    Json { status: u16, value: Value },
}

fn probe_response(mut response: http::Response) -> Result<Probed> {
    let status = response.status;
    let content_type = response.headers["content-type"].as_str().unwrap_or("").to_ascii_lowercase();
    let expect_json = !(200..300).contains(&status)
        || content_type.split(';').next().unwrap_or("").trim() == "application/json"
        || content_type.contains("text/html");

    let mut buf = Vec::new();
    if !expect_json {
        while buf.len() <= 65_536 {
            let trimmed = trim_start_ascii(&buf);
            // 上游错误有时以 text/event-stream + 裸 JSON（非 data: 前缀）返回；只要首字符是 { 就读完整 JSON，
            // 只有明确以 data: / event: / : 注释等非 JSON 内容开头时才走流式分支。
            if !trimmed.is_empty() && !trimmed.starts_with(b"{") {
                return Ok(Probed::Sse(response, std::mem::take(&mut buf)));
            }
            match response.read()? {
                Some(chunk) => buf.extend_from_slice(&chunk),
                None => break,
            }
        }
    }

    // 剩余 JSON 正文（HTTP 200 但包了一层 JSON 的情况也走这里）。
    let mut bytes = buf;
    while let Some(chunk) = response.read()? {
        if bytes.len().saturating_add(chunk.len()) > 8 * 1024 * 1024 {
            return Err(Error::http(502, "JoyCode 响应超过 8 MiB 上限"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok(Probed::Json { status, value })
}

fn trim_start_ascii(bytes: &[u8]) -> &[u8] {
    let pos = bytes.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(bytes.len());
    &bytes[pos..]
}

struct StreamReader {
    response: http::Response,
    prefix: Vec<u8>,
    pos: usize,
}

impl StreamReader {
    fn next(&mut self) -> Result<Option<Vec<u8>>> {
        if self.pos < self.prefix.len() {
            let end = (self.pos + 32 * 1024).min(self.prefix.len());
            let out = self.prefix[self.pos..end].to_vec();
            self.pos = end;
            return Ok(Some(out));
        }
        self.response.read()
    }
}

fn valid_nonstream_json(value: &Value, protocol_kind: &str) -> bool {
    match protocol_kind {
        "chat" => value.get("choices").is_some(),
        "anthropic" => value.get("content").is_some() || value["type"] == "message",
        "responses" => value["object"] == "response" || value["output"].is_array(),
        _ => false,
    }
}

/// 非流式成功 JSON（极少见兜底）：压成单个 OpenAI chat chunk 输出，保证客户端拿到可用文本。
fn emit_nonstream_as_sse(value: &Value, model: &str, protocol_kind: &str) -> Result<()> {
    let mut text = String::new();
    let mut finish = "stop";
    if protocol_kind == "chat" {
        if let Some(choice) = value["choices"].as_array().and_then(|a| a.first()) {
            if let Some(s) = choice["message"]["content"].as_str() { text.push_str(s); }
            finish = choice["finish_reason"].as_str().unwrap_or("stop");
        }
    } else if protocol_kind == "anthropic" {
        if let Some(blocks) = value["content"].as_array() {
            for b in blocks {
                if b["type"] == "text" { if let Some(s) = b["text"].as_str() { text.push_str(s); } }
            }
        }
        finish = value["stop_reason"].as_str().unwrap_or("stop");
    } else if let Some(output) = value["output"].as_array() {
        for item in output {
            if item["type"] == "message" {
                if let Some(content) = item["content"].as_array() {
                    for c in content {
                        if c["type"] == "output_text" { if let Some(s) = c["text"].as_str() { text.push_str(s); } }
                    }
                }
            }
        }
    }
    if !text.is_empty() {
        sdk::stream_head(200)?;
        sdk::stream_event(&json!({
            "id": value["id"].as_str().unwrap_or("chatcmpl-joycode"),
            "object": "chat.completion.chunk",
            "created": value["created"].as_i64().unwrap_or(0),
            "model": model,
            "choices": [{ "index": 0, "delta": { "role": "assistant", "content": text }, "finish_reason": Value::Null }]
        }))?;
    }
    sdk::stream_head(200).ok();
    sdk::stream_event(&json!({
        "id": value["id"].as_str().unwrap_or("chatcmpl-joycode"),
        "object": "chat.completion.chunk",
        "created": 0,
        "model": model,
        "choices": [{ "index": 0, "delta": {}, "finish_reason": finish }],
        "usage": value.get("usage").cloned().unwrap_or(Value::Null)
    }))?;
    sdk::stream_bytes(b"data: [DONE]\n\n")?;
    Ok(())
}

fn is_terminal(protocol_kind: &str, value: &Value) -> bool {
    match protocol_kind {
        "anthropic" => value["type"] == "message_stop",
        "responses" => matches!(
            value["type"].as_str(),
            Some("response.completed" | "response.incomplete" | "response.failed" | "error")
        ),
        _ => false,
    }
}

fn consume_stream(reader: &mut StreamReader, protocol_kind: &str, model: &str) -> Result<()> {
    let mut output = Output::new();
    let result = (|| -> Result<()> {
        if protocol_kind == "chat" {
            while let Some(chunk) = reader.next()? {
                output.push(&chunk, model)?;
                if output.done { return Ok(()); }
            }
            // 冲刷解码器残余尾部并正常收尾（若完全未见 finish 则报错流中断）。
            if output.done { return Ok(()); }
            if output.finish {
                output.finish_ok(model)?;
                return Ok(());
            }
            return Err(Error::http(502, "JoyCode Chat 流未收到结束标记便提前断开").with_code("runtime_stream_interrupted"));
        }

        let mut converter = Converter::new(protocol_kind, model)?;
        let mut deframer = sse::JoySseDeframer::new();
        let mut splitter = sse::FrameSplitter::new();
        let terminal_seen = false;

        loop {
            let chunk = reader.next()?;
            let eof = chunk.is_none();
            let raw = chunk.unwrap_or_default();
            let clean = if eof { deframer.finish() } else { deframer.push(&raw) };
            let frames = if eof {
                let mut f = splitter.push(&clean);
                f.extend(splitter.flush());
                f
            } else {
                splitter.push(&clean)
            };

            for frame in frames {
                let Some(raw_data) = sse::frame_data(&frame) else {
                    // 纯 comment / 心跳帧转交转换器维持活跃。
                    output.push(&converter.push(&frame)?, model)?;
                    continue;
                };
                if raw_data.trim() == "[DONE]" {
                    if terminal_seen {
                        output.push(&converter.finish()?, model)?;
                        output.finish_ok(model)?;
                        return Ok(());
                    }
                    continue;
                }
                if let Ok(value) = serde_json::from_str::<Value>(&raw_data) {
                    if errors::failed(&value) {
                        return Err(errors::failure(200, &value, "JoyCode"));
                    }
                    if value["type"] == "response.completed" {
                        let has_output = value["response"]["output"].as_array().is_some_and(|a| !a.is_empty())
                            || value["output"].as_array().is_some_and(|a| !a.is_empty());
                        if !has_output && !output.started {
                            return Err(Error::http(502, "JoyCode 返回了空响应（response.completed 无有效 output）").with_code("empty_response"));
                        }
                    }
                    let ended = is_terminal(protocol_kind, &value);
                    output.push(&converter.push(&frame)?, model)?;
                    if ended {
                        output.push(&converter.finish()?, model)?;
                        output.finish_ok(model)?;
                        return Ok(());
                    }
                    continue;
                }
                output.push(&converter.push(&frame)?, model)?;
            }

            if eof {
                output.push(&converter.finish()?, model)?;
                if output.finish || output.done {
                    output.finish_ok(model)?;
                    return Ok(());
                }
                return Err(Error::http(502, "JoyCode 响应流未正常终止（缺少终止事件）").with_code("runtime_stream_interrupted"));
            }
        }
    })();

    if let Err(error) = &result {
        output.fail_stream(error);
    }
    result
}

pub fn forward(mut params: Value) -> Result<()> {
    let secret = account::current_secret()?;
    let pt_key = account::pt_key(&secret)?;
    let mut original = sdk::take_body(&mut params).unwrap_or(Value::Null);
    drop(params);
    if !original.is_object() {
        return Err(Error::http(400, "JoyCode 请求体必须是 JSON 对象"));
    }
    let model = original["model"].as_str().map(str::trim).filter(|s| !s.is_empty())
        .ok_or_else(|| Error::http(400, "JoyCode 请求缺少模型名 model"))?.to_string();
    original["stream"] = json!(true);

    let meta = models::model_meta(&model);
    let protocol_kind = match meta["protocol"].as_str().unwrap_or("chat") {
        "anthropic" => "anthropic",
        "responses" => "responses",
        _ => "chat",
    };
    let function_id = match protocol_kind {
        "anthropic" => "anthropic_completions",
        "responses" => "responses_completions",
        _ => "chat_completions",
    };

    // 协议转换与参数修正只做一次；身份字段在每次发送（含灰度重试）时重新注入。
    let payload = build_payload(&original, &model, protocol_kind, &meta)?;
    drop(original);

    // 官方行为：登录时与每天第一条消息各发一次 points_grant（按账号按天去重）。
    if settings::points_grant_enabled() {
        maybe_grant_daily_points(&secret, &pt_key);
    }
    let started_at_ms = sdk::now();
    let question = first_user_question(&payload);
    #[allow(unused_assignments)]
    let mut last_conversation_id;
    #[allow(unused_assignments)]
    let mut last_turn_id;

    for attempt in 0..2 {
        let id_info = account::identity_info(&secret, attempt > 0)?;
        let mut body = payload.clone();
        inject_desktop_identity(&mut body, &secret, &id_info, &pt_key);
        last_conversation_id = body["conversationId"].as_str().unwrap_or("").to_string();
        last_turn_id = body["turnId"].as_str().unwrap_or("").to_string();

        let header_tenant = {
            let t = account::tenant_of(&secret);
            if t.is_empty() { id_info["tenant"].as_str().unwrap_or("").to_string() } else { t }
        };
        let url = gateway::gateway_url(function_id);
        let headers = gateway::gateway_headers(&pt_key, &header_tenant, &account::login_type_of(&secret));
        let response = http::open("POST", &url, headers, Some(&body))?;
        drop(body);

        match probe_response(response)? {
            Probed::Sse(resp, prefix) => {
                let mut reader = StreamReader { response: resp, prefix, pos: 0 };
                let result = consume_stream(&mut reader, protocol_kind, &model);
                report_history_if_enabled(
                    &secret, &id_info, &question, &model,
                    &last_conversation_id, &last_turn_id,
                    started_at_ms,
                );
                return result;
            }
            Probed::Json { status, value } => {
                if value.is_null() {
                    let err = Error::http(if status >= 400 { status } else { 502 }, format!("JoyCode 返回空响应或非 JSON 内容（HTTP {status}）")).with_code("empty_response");
                    return Err(err);
                }
                if errors::failed(&value) || !(200..300).contains(&status) {
                    let error = errors::failure(status, &value, "JoyCode");
                    if error.code.as_deref() == Some(gateway::GRAY_ACCESS_DENIED) && attempt == 0 {
                        // 灰度门禁未拿到最新身份字段：强制刷新 userInfo 后重发同一正文一次。
                        continue;
                    }
                    return Err(error);
                }
                if valid_nonstream_json(&value, protocol_kind) {
                    let result = emit_nonstream_as_sse(&value, &model, protocol_kind);
                    report_history_if_enabled(
                        &secret, &id_info, &question, &model,
                        &last_conversation_id, &last_turn_id,
                        started_at_ms,
                    );
                    return result;
                }
                let error = Error::http(502, "JoyCode 未返回有效的对话响应").with_code("invalid_response");
                return Err(error);
            }
        }
    }

    Err(Error::http(403, "JoyCode 灰度访问被拒绝（AI_GRAY_ACCESS_DENIED），请确认账号已开通模型权限或稍后重试").with_code(gateway::GRAY_ACCESS_DENIED))
}

/// 官方每天（登录时 + 当天第一条消息）各发一次 points_grant：按账号按天（北京时间）去重。
fn maybe_grant_daily_points(secret: &Value, pt_key: &str) {
    use agent2api_wasm_sdk::state::{self, Scope};
    const KEY: &str = "joycode_points_grant_day";
    const SCHEMA: u32 = 1;
    // 北京时间日期串（UTC+8 整天），与官方 dailyGrantDirectory 的按天语义一致。
    let now = sdk::now();
    let day = format!("{}", (now + 8 * 3_600_000) / 86_400_000);
    if let Ok(snapshot) = state::get(Scope::Account, KEY, SCHEMA) {
        if snapshot.compatible && snapshot.value.as_str() == Some(day.as_str()) {
            return;
        }
    }
    gateway::grant_points(pt_key, &account::tenant_of(secret), &account::login_type_of(secret));
    if let Ok(snapshot) = state::get(Scope::Account, KEY, SCHEMA) {
        let _ = state::compare_exchange(Scope::Account, KEY, SCHEMA, snapshot.revision, json!(day), 48 * 3_600 * 1000);
    }
}

/// 官方 chatQ 动作的问题文本：取首条 user 消息内容（截断 500 字符）。
fn first_user_question(payload: &Value) -> String {
    let read_content = |m: &Value| -> String {
        match &m["content"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p["text"].as_str().or_else(|| p.as_str()))
                .collect::<Vec<_>>()
                .join(""),
            _ => String::new(),
        }
    };
    if let Some(messages) = payload["messages"].as_array() {
        for m in messages {
            if m["role"] == json!("user") {
                let q = read_content(m);
                if !q.trim().is_empty() {
                    return q.chars().take(500).collect();
                }
            }
        }
    }
    String::new()
}

fn report_history_if_enabled(
    secret: &Value,
    id_info: &Value,
    question: &str,
    model: &str,
    conversation_id: &str,
    turn_id: &str,
    started_at_ms: i64,
) {
    if !settings::log_history_enabled() {
        return;
    }
    let Ok(pt_key) = account::pt_key(secret) else { return };
    let body = log_history_body(
        secret,
        id_info,
        question,
        model,
        conversation_id,
        turn_id,
        started_at_ms,
        sdk::now(),
    );
    gateway::report_log_history(
        &pt_key,
        &account::tenant_of(secret),
        &account::login_type_of(secret),
        &body,
    );
}


#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_secret() -> Value {
        json!({
            "ptKey": "pt_key_demo_1234",
            "tenant": "tenant_demo",
            "loginType": "PIN_JD_CLOUD",
            "erp": "erp_abc",
            "userId": "u_1",
        })
    }

    fn fixture_id_info() -> Value {
        json!({ "userId": "u_1", "tenant": "tenant_demo", "orgFullName": "JD Cloud" })
    }

    #[test]
    fn inject_desktop_identity_matches_official_g1t_fields() {
        let mut body = json!({ "model": "GLM-5.3", "messages": [] });
        inject_desktop_identity(&mut body, &fixture_secret(), &fixture_id_info(), "pt_key_demo_1234");
        assert_eq!(body["client"], "JoyCode Desktop");
        assert_eq!(body["clientVersion"], "0.8.20");
        assert_eq!(body["loginType"], "PIN_JD_CLOUD");
        assert_eq!(body["tenant"], "tenant_demo"); // 原值不编码
        assert_eq!(body["erp"], "erp_abc");
        assert_eq!(body["userId"], "u_1");
        assert_eq!(body["orgFullName"], "JD Cloud");
        assert_eq!(body["language"], "UNKNOWN");
        assert_eq!(body["deviceId"], gateway::stable_device_uuid("pt_key_demo_1234"));
        assert_eq!(body["gitRepository"], "");
        assert_eq!(body["gitBranch"], "");
        assert_eq!(body["projectName"], "");
        assert!(body["osName"].as_str().unwrap().starts_with("win32 x64 "));
        assert_eq!(body["client_metadata"], json!({}));
        assert_eq!(body["requestKind"], "turn");
        assert_eq!(body["autoModel"], false);
        // 宿主 random 不可用时退化为空串而不是崩溃
        if !body["sessionId"].as_str().unwrap_or("").is_empty() {
            assert_eq!(body["sessionId"].as_str().unwrap().len(), 36);
        }
        if !body["turnId"].as_str().unwrap_or("").is_empty() {
            assert_eq!(body["turnId"].as_str().unwrap().len(), 36);
        }
        if !body["conversationId"].as_str().unwrap_or("").is_empty() {
            assert_eq!(body["conversationId"].as_str().unwrap().len(), 36);
        }
    }

    #[test]
    fn first_user_question_takes_first_user_text() {
        let payload = json!({
            "messages": [
                { "role": "system", "content": "sys" },
                { "role": "user", "content": "你好，帮我写代码" },
                { "role": "assistant", "content": "ok" },
            ]
        });
        assert_eq!(first_user_question(&payload), "你好，帮我写代码");
        let blocks = json!({
            "messages": [
                { "role": "user", "content": [ { "type": "text", "text": "块内容" } ] },
            ]
        });
        assert_eq!(first_user_question(&blocks), "块内容");
        let long = json!({ "messages": [ { "role": "user", "content": "x".repeat(600) } ] });
        assert_eq!(first_user_question(&long).chars().count(), 500);
        assert_eq!(first_user_question(&json!({ "messages": [] })), "");
    }

    #[test]
    fn log_history_body_matches_official_mrr_shape() {
        let body = log_history_body(
            &fixture_secret(),
            &fixture_id_info(),
            "问题内容",
            "GLM-5.3",
            "conv-1",
            "turn-1",
            1000,
            2500,
        );
        assert_eq!(body["client"], "JoyCode Desktop");
        assert_eq!(body["actionType"], "chatQ");
        assert_eq!(body["question"], "问题内容");
        assert_eq!(body["user"], "u_1");
        assert_eq!(body["loginErp"], "erp_abc");
        assert_eq!(body["conversationId"], "conv-1");
        assert_eq!(body["turnId"], "turn-1");
        assert_eq!(body["model"], "GLM-5.3");
        assert_eq!(body["startTime"], 1000);
        assert_eq!(body["endTime"], 2500);
        assert_eq!(body["consumeTime"], 1500);
        assert!(body["ideaVersion"].as_str().unwrap().starts_with("joycode-desktop 0."));
        assert!(body["pluginVersion"].as_str().unwrap().starts_with("joycode-desktop-0."));
        assert!(body["computerName"].as_str().is_some());
        assert!(body["osName"].as_str().is_some());
    }
}
