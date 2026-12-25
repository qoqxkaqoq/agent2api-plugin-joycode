//! conversation 对话转发：
//! 宿主传入统一 OpenAI Chat 正文，本模块按模型目录 adapterType 选择 JoyCode 上游协议与 functionId，
//! 经宿主 protocol.convert.v1 转换请求/响应（非 chat 时），注入 JoyCode 身份字段，还原额外 SSE 包裹层。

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

    for attempt in 0..2 {
        let id_info = account::identity_info(&secret, attempt > 0)?;
        let mut body = payload.clone();
        body["userId"] = id_info["userId"].clone();
        body["tenant"] = id_info["tenant"].clone();
        body["orgFullName"] = id_info["orgFullName"].clone();
        body["language"] = json!("UNKNOWN");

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
                return consume_stream(&mut reader, protocol_kind, &model);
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
                    return emit_nonstream_as_sse(&value, &model, protocol_kind);
                }
                let error = Error::http(502, "JoyCode 未返回有效的对话响应").with_code("invalid_response");
                return Err(error);
            }
        }
    }

    Err(Error::http(403, "JoyCode 灰度访问被拒绝（AI_GRAY_ACCESS_DENIED），请确认账号已开通模型权限或稍后重试").with_code(gateway::GRAY_ACCESS_DENIED))
}
