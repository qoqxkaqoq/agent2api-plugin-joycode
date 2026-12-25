#!/usr/bin/env python3
"""在本地 wasmtime 沙箱中加载打包好的 joycode.wasm，并模拟 Agent2API 宿主接口做端到端验证。

- 只声明并实现 agent2api.call / agent2api.read 两个导入，校验插件无 WASI 依赖。
- http.open / http.read 真实请求 https://api-ai.jd.com（白名单内域名），其他能力（状态、目录、流式输出）在内存模拟。
- 默认从 %USERPROFILE%/.joycode/auth.json 读取本机 JoyCode 官方客户端登录态，也可通过 --pt-key 参数传入。
- 脚本不会打印完整 ptKey，所有输出中的票据都会被替换为 <redacted>。

依赖：pip install wasmtime
"""
from __future__ import annotations

import argparse
import base64
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
import zipfile
from pathlib import Path

import wasmtime

ROOT = Path(__file__).resolve().parent.parent


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--zip", default=None, help="插件 zip 路径（默认取 dist 下最新包）")
    parser.add_argument("--pt-key", default=None)
    parser.add_argument("--tenant", default=None)
    parser.add_argument("--login-type", default="PIN_JD_CLOUD")
    parser.add_argument("--model", default=None, help="指定对话测试模型 ID")
    parser.add_argument("--max-tokens", type=int, default=64)
    args = parser.parse_args()

    zip_path = Path(args.zip) if args.zip else sorted((ROOT / "dist").glob("agent2api-wasm-joycode-*-wasm32-unknown-unknown.zip"))[-1]
    with zipfile.ZipFile(zip_path) as zf:
        pack = json.loads(zf.read("pack.json"))
        wasm_bytes = zf.read(pack["entry"]["wasm32-unknown-unknown"])
        wasm_manifest = json.loads(zf.read("wasm.json"))
    print(f"[0] 加载插件包: {zip_path.name} (id={pack['id']}, wasm={len(wasm_bytes)} bytes)")

    secret_raw = None
    if args.pt_key:
        secret_raw = {"tokens": {"access_token": args.pt_key}, "tenant": args.tenant or "", "login_type": args.login_type}
    else:
        auth_file = Path.home() / ".joycode" / "auth.json"
        if not auth_file.is_file():
            print(f"未找到 {auth_file}，请用 --pt-key 传入票据", file=sys.stderr)
            return 2
        secret_raw = json.loads(auth_file.read_text(encoding="utf-8"))
    pt_key = secret_raw["tokens"]["access_token"]
    tenant = secret_raw.get("tenant") or ""

    engine = wasmtime.Engine()
    module = wasmtime.Module(engine, wasm_bytes)

    # 1. 校验导入导出契约
    for imp in module.imports:
        assert imp.module == "agent2api", f"不允许的非沙箱导入: {imp.module}.{imp.name}"
        assert imp.name in ("call", "read"), f"未知导入函数: {imp.name}"
    print(f"[1] 导入检查通过: {[(i.module, i.name) for i in module.imports]}（无 WASI）")

    store = wasmtime.Store(engine)
    linker = wasmtime.Linker(engine)

    state: dict = {
        "last_reply": b"",
        "conns": {},
        "account": None,
        "catalog": {"models": [], "meta": {}},
        "states": {},
        "stream_status": None,
        "stream_chunks": [],
        "managed": {
            "flow": "managed_testflow123",
            "expected": "step_init_1",
            "input": None,
            "input_taken": False,
            "published": None,
            "loopback_opened": False,
        },
    }
    allowed_hosts = {o.replace("https://", "") for o in wasm_manifest.get("origins", [])}
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def handle_host(req: dict) -> object:
        method = req.get("method", "")
        p = req.get("params") or {}

        if method == "clock.now":
            return int(time.time() * 1000)
        if method == "random.bytes":
            n = int(p.get("length", 16))
            return base64.b64encode(os.urandom(n)).decode()
        if method == "settings.get":
            return None  # 使用插件默认值

        if method == "http.open":
            url = p["url"]
            host = urllib.parse.urlsplit(url).hostname or ""
            assert host in allowed_hosts, f"插件请求了未声明域名: {host}"
            body_b64 = p.get("body")
            data = base64.b64decode(body_b64) if isinstance(body_b64, str) and body_b64 else None
            headers = {str(k): str(v) for k, v in (p.get("headers") or {}).items()}
            timeout = (p.get("timeout_ms") or 120_000) / 1000.0
            ureq = urllib.request.Request(url, data=data, headers=headers, method=p.get("method", "POST"))
            try:
                resp = opener.open(ureq, timeout=timeout)
            except urllib.error.HTTPError as http_err:
                resp = http_err  # HTTPError 也是可读的响应对象
            conn_id = uuid.uuid4().hex
            state["conns"][conn_id] = resp
            lower_headers = {k.lower(): v for k, v in resp.headers.items()}
            return {"status": resp.status, "headers": lower_headers, "id": conn_id}

        if method == "http.read":
            conn = state["conns"].get(p["id"])
            if conn is None:
                return {"data": "", "done": True}
            chunk = conn.read1(65536) if hasattr(conn, "read1") else conn.read(65536)
            if not chunk:
                return {"data": "", "done": True}
            return {"data": base64.b64encode(chunk).decode(), "done": False}

        if method == "http.close":
            conn = state["conns"].pop(p["id"], None)
            if conn is not None:
                try:
                    conn.close()
                except Exception:
                    pass
            return {}

        if method == "account.get":
            assert state["account"] is not None, "当前无账号上下文"
            return state["account"]

        if method == "catalog.get":
            return state["catalog"]

        if method in ("state.get", "state.compare_exchange"):
            scope = p.get("scope", "")
            key = p.get("key", "")
            skey = (scope, p.get("conversation") or "", key)
            entry = state["states"].get(skey)
            now_ms = int(time.time() * 1000)
            if entry and entry[2] is not None and entry[2] <= now_ms:
                state["states"].pop(skey, None)
                entry = None
            if method == "state.get":
                if entry is None:
                    return {"revision": 0, "schema": p.get("schema", 1), "value": None, "compatible": True}
                return {"revision": entry[0], "schema": p.get("schema", 1), "value": entry[1], "compatible": True}
            # compare_exchange
            rev = entry[0] if entry else 0
            if rev != p.get("revision", 0):
                return {"updated": False}
            ttl = p.get("ttl_ms")
            exp = (now_ms + int(ttl)) if ttl else None
            state["states"][skey] = (rev + 1, p.get("value"), exp)
            return {"updated": True}

        if method == "stream.head":
            state["stream_status"] = p.get("status")
            return {}
        if method == "stream.chunk":
            state["stream_chunks"].append(base64.b64decode(p.get("data", "")))
            return {}

        if method in ("lock.acquire",):
            return "sim-lock-1"
        if method in ("lock.release",):
            return {}

        # —— 主程序托管登录模拟（按 Agent2API core/login/managed 契约实现）——
        if method == "login.context":
            assert not p, "login.context 不接受参数"
            return {
                "provider": "joycode",
                "flow": state["managed"]["flow"],
                "methodIndex": 0,
                "interaction": state["managed"]["expected"],
                "expiresAt": int(time.time() * 1000) + 600000,
                "remainingMs": 600000,
                "authorizationOrigins": ["https://joycode.jd.com"],
            }
        if method == "login.loopback.open":
            assert set(p.keys()) == {"profile", "expected"}, p.keys()
            assert p["profile"] == "joycode.web.v1" and p["expected"] == state["managed"]["expected"]
            state["managed"]["loopback_opened"] = True
            return {"leaseId": "lease-sim-1", "callbackUrl": "http://127.0.0.1:45678/", "expiresAt": int(time.time() * 1000) + 600000}
        if method == "login.step.publish":
            assert p.get("expected") == state["managed"]["expected"]
            assert p.get("browser") is not None
            state["managed"]["published"] = p["browser"]
            return {"type": "managed", "id": "step_next_1", "status": "ready", "flow": state["managed"]["flow"], "browser": p["browser"]}
        if method == "login.input.take":
            assert not p, "login.input.take 不接受参数"
            assert state["managed"]["input"] is not None and not state["managed"]["input_taken"], "登录材料不可重复消费"
            state["managed"]["input_taken"] = True
            return state["managed"]["input"]

        raise RuntimeError(f"模拟宿主未实现的能力: {method} params_keys={list(p.keys())}")

    def host_call(caller: wasmtime.Caller, ptr: int, length: int) -> int:
        mem = caller.get("memory")
        raw = bytes(mem.read(caller, ptr, ptr + length))
        req = json.loads(raw.decode("utf-8"))
        try:
            result = handle_host(req)
            reply = json.dumps({"result": result}, ensure_ascii=False).encode("utf-8")
        except Exception as exc:  # noqa: BLE001
            reply = json.dumps({"error": {"message": f"sim host error: {exc}"}}, ensure_ascii=False).encode("utf-8")
        state["last_reply"] = reply
        return len(reply)

    def host_read(caller: wasmtime.Caller, ptr: int, capacity: int) -> int:
        reply = state["last_reply"]
        assert len(reply) <= capacity, f"reply {len(reply)} > capacity {capacity}"
        mem = caller.get("memory")
        mem.write(caller, reply, ptr)
        return len(reply)

    ty = wasmtime.FuncType([wasmtime.ValType.i32(), wasmtime.ValType.i32()], [wasmtime.ValType.i32()])
    linker.define(store, "agent2api", "call", wasmtime.Func(store, ty, host_call, access_caller=True))
    linker.define(store, "agent2api", "read", wasmtime.Func(store, ty, host_read, access_caller=True))

    instance = linker.instantiate(store, module)
    exports = instance.exports(store)
    for name in ("memory", "a2a_abi_version", "a2a_message_limit", "a2a_alloc", "a2a_call"):
        assert name in exports, f"缺少导出: {name}"
    mem = exports["memory"]
    alloc = exports["a2a_alloc"]
    call = exports["a2a_call"]

    abi = exports["a2a_abi_version"](store)
    msg_limit = exports["a2a_message_limit"](store)
    print(f"[1] 导出检查通过: ABI={abi}, a2a_message_limit={msg_limit} ({msg_limit // 1024 // 1024} MiB)")

    def rpc(method: str, params: dict):
        req = json.dumps({"method": method, "params": params}, ensure_ascii=False).encode("utf-8")
        ptr = alloc(store, len(req))
        mem.write(store, req, ptr)
        packed = call(store, ptr, len(req)) & 0xFFFFFFFFFFFFFFFF
        out_len = (packed >> 32) & 0xFFFFFFFF
        out_ptr = packed & 0xFFFFFFFF
        reply = bytes(mem.read(store, out_ptr, out_ptr + out_len))
        parsed = json.loads(reply.decode("utf-8"))
        if "error" in parsed:
            err = parsed["error"]
            err["__rpc_failed"] = True
            return err
        return parsed.get("result")

    def redact(obj):
        s = json.dumps(obj, ensure_ascii=False)
        if pt_key:
            s = s.replace(pt_key, "<redacted>")
        return s

    # 2. init & provider.info & auth.methods
    init = rpc("init", {})
    assert isinstance(init, list) and init[0]["id"] == "joycode", init
    info = rpc("provider.info", {})
    assert info["capabilities"]["chat"] and info["capabilities"]["usage"]
    methods = rpc("admin.action", {"action": "auth.methods", "payload": {"locale": "zh-CN"}, "provider": "joycode"})
    m_list = methods["methods"]
    assert m_list[0]["type"] == "oauth" and m_list[1]["type"] == "api", m_list
    assert m_list[1]["label"].startswith("粘贴"), m_list[1]["label"]
    print(f"[2] init / provider.info / auth.methods 通过（{len(m_list)} 种登录方式，默认模型 {len(info['default_models'])} 个）")

    # 3. account.normalize（粘贴完整 auth.json 内容）
    norm = rpc("account.normalize", {
        "source": {"kind": "manual", "payload": {"inputs": {"token": json.dumps(secret_raw), "tenant": "", "loginType": ""}}},
        "provider": "joycode",
    })
    assert not norm.get("__rpc_failed"), f"account.normalize 失败: {redact(norm)}"
    assert norm["secret"]["userId"] and norm["secret"]["ptKey"] == pt_key
    print(f"[3] account.normalize 通过（WASM 内实测 joycode_userInfo 成功，userId={norm['secret']['userId']}，identity={norm['identity']}）")

    state["account"] = {
        "id": norm["identity"], "provider": "joycode",
        "secret": norm["secret"], "public": norm["public"],
    }

    # 4. 托管浏览器登录模拟（loopback 申请 -> 发布步骤 -> 自动回调 take_input -> done）
    mg = state["managed"]
    ls = rpc("login.start", {
        "provider": "joycode", "flow": mg["flow"], "account": "",
        "method": "browser", "payload": {}, "interaction": mg["expected"],
    })
    assert ls.get("flow") == mg["flow"] and not ls.get("__rpc_failed"), redact(ls)
    assert mg["loopback_opened"] and mg["published"] is not None, mg
    pub_url = mg["published"]["url"]
    assert mg["published"].get("leaseId") == "lease-sim-1" and mg["published"].get("browserMode") == "external"
    q = urllib.parse.parse_qs(urllib.parse.urlsplit(pub_url).query)
    assert pub_url.startswith("https://joycode.jd.com/login/"), pub_url
    auth_key = q["authKey"][0]
    assert q["authPort"] == ["45678"], f"登录 URL authPort 未使用监听器端口: {q}"

    # 模拟主程序监听器收到回调后调用 login.callback（自动路径，不走手动粘贴）
    mg["expected"] = "step_next_1"
    mg["input"] = {"url": f"http://127.0.0.1:45678/?authPort=45678&authKey={auth_key}&pt_key={urllib.parse.quote(pt_key)}&loginType=PIN_JD_CLOUD&tenant={urllib.parse.quote(tenant)}"}
    mg["input_taken"] = False
    ok_cb = rpc("login.callback", {
        "provider": "joycode", "flow": mg["flow"], "account": "",
        "method": "browser", "payload": {}, "interaction": "step_next_1",
    })
    assert ok_cb.get("state") == "done", redact(ok_cb)
    assert mg["input_taken"], "login.callback 必须消费 login.input.take 材料"
    assert ok_cb["account"]["secret"]["userId"], redact(ok_cb)

    # 单独验证 authKey 不匹配的链接被拒绝（单独会话模拟）
    mg["flow"] = "managed_testflow_2"
    mg["expected"] = "step_init_2"
    ls2 = rpc("login.start", {"provider": "joycode", "flow": mg["flow"], "account": "", "method": "browser", "payload": {}, "interaction": mg["expected"]})
    assert ls2.get("flow") == mg["flow"], ls2
    mg["expected"] = "step_next_1"
    mg["input"] = {"url": f"http://127.0.0.1:45678/?authKey=wrong_auth_key&pt_key={pt_key}"}
    mg["input_taken"] = False
    bad_cb = rpc("login.callback", {"provider": "joycode", "flow": mg["flow"], "account": "", "method": "browser", "payload": {}, "interaction": "step_next_1"})
    assert bad_cb.get("state") == "failed" and mg["input_taken"], redact(bad_cb)

    pl = rpc("login.poll", {"provider": "joycode", "flow": mg["flow"], "account": "", "method": "browser", "payload": {}, "interaction": "step_next_1"})
    assert pl.get("state") == "pending", pl
    print("[4] 托管浏览器登录通过（监听器端口绑定登录 URL、回调自动消费 input.take、authKey 防串号生效）")

    # 4.5 宿主 RPC 契约：token.ensure / token.refresh 必须返回字符串，token.expiring 必须返回布尔
    # 严格对应主程序 plugin_host/rpc.rs ensure_access_token (.as_str) / check_credentials_expiring_within (.as_bool)
    te = rpc("token.ensure", {"provider": "joycode", "account": "sim-account"})
    assert isinstance(te, str) and te == pt_key, "token.ensure 必须返回字符串 ptKey"
    tr = rpc("token.refresh", {"provider": "joycode", "account": "sim-account"})
    assert isinstance(tr, str) and tr == pt_key, "token.refresh 必须返回字符串 ptKey"
    tx = rpc("token.expiring", {"provider": "joycode", "account": "sim-account", "minLeadMs": 0})
    assert tx is False, f"token.expiring 必须返回布尔值: {tx!r}"

    # 4.6 classify 必须严格符合宿主 proto::ErrorClass 封闭四档（tag="kind"），否则宿主报 unknown variant
    def assert_error_class(value: dict, expected_kind: str, expected_status: int | None = None):
        assert not value.get("__rpc_failed"), value
        kind = value.get("kind")
        assert kind in ("quota_limited", "token_expired", "content_blocked", "fatal"), f"非法 ErrorClass.kind: {value}"
        if expected_kind is not None:
            assert kind == expected_kind, f"kind 期望 {expected_kind} 实得 {value}"
        assert isinstance(value.get("message"), str) and value["message"], f"ErrorClass 必须有 message: {value}"
        if kind != "token_expired":
            st = value.get("status")
            assert isinstance(st, int) and 400 <= st < 600, f"ErrorClass.status 非法: {value}"
            if expected_status is not None:
                assert st == expected_status, f"status 期望 {expected_status} 实得 {value}"

    assert_error_class(rpc("classify", {"status": 403, "body": {
        "message": "访问受限，请联系管理员开通", "code": None, "providerCode": "AI_GRAY_ACCESS_DENIED", "upstreamCode": None,
    }}), "fatal", 403)
    assert_error_class(rpc("classify", {"status": 403, "body": {
        "message": "无权限", "code": None, "providerCode": "empty_response",
    }}), "fatal", 403)
    assert_error_class(rpc("classify", {"status": 401, "body": {"message": "过期", "providerCode": "joycode_auth_expired"}}), "token_expired")
    assert_error_class(rpc("classify", {"status": 429, "body": {"message": "限流", "code": 1051}}), "quota_limited", 429)
    print("[4.6] classify 封闭枚举契约通过（fatal / token_expired / quota_limited，灰度码经 providerCode 识别）")

    # 5. 模型目录刷新与缓存
    mr = rpc("models.refresh", {"force": True, "provider": "joycode"})
    assert mr.get("refreshed") is True and mr.get("count", 0) > 0, redact(mr)
    # 主程序 refresh_models 对 WASM 的额外校验：count == len(models)、meta.remote、meta.refreshed_at >= 0
    assert mr["count"] == len(mr["models"]), "count 必须等于 models 长度"
    assert mr["meta"]["remote"] is True and mr["meta"]["refreshed_at"] >= 0, mr["meta"]
    assert all(m.get("id", "").strip() for m in mr["models"])
    state["catalog"] = {"models": mr["models"], "meta": mr.get("meta", {})}
    ml = rpc("models.list", {"provider": "joycode"})
    assert ml["models"] and len(ml["models"]) == mr["count"], ml
    print(f"[5] models.refresh / models.list 通过（WASM 内拉取到 {mr['count']} 个模型，首个：{ml['models'][0]['id']}）")

    # 6. 积分用量查询
    uq = rpc("usage.query", {"provider": "joycode"})
    assert not uq.get("__rpc_failed"), redact(uq)
    assert uq["windows"] and uq["credits"], uq
    print(f"[6] usage.query 通过：plan={uq.get('plan')}，窗口数={len(uq['windows'])}，首个剩余={uq['credits'][0].get('remain')}")

    # 7. 真实对话流式转发
    model_id = args.model or ml["models"][0]["id"]
    state["stream_chunks"] = []
    state["stream_status"] = None
    conv = rpc("conversation", {
        "provider": "joycode",
        "model": model_id,
        "body": {
            "model": model_id,
            "messages": [{"role": "user", "content": "请只回复两个字母：OK"}],
            "max_tokens": args.max_tokens,
            "stream": True,
        },
    })
    if conv is not None and conv.get("__rpc_failed"):
        # 上游灰度门禁拦截（账号未开通/被管理员限制）时，插件必须返回 HTTP 403 + AI_GRAY_ACCESS_DENIED，而非自造错误码。
        if conv.get("status") == 403 and conv.get("code") == "AI_GRAY_ACCESS_DENIED":
            cls = rpc("classify", {"status": 403, "body": {
                "message": conv.get("message"), "code": None,
                "providerCode": conv.get("code"), "upstreamCode": conv.get("upstream_code"),
            }})
            assert_error_class(cls, "fatal", 403)
            print(f"[7] 注意：上游当前拒绝该账号模型调用（HTTP 403 / AI_GRAY_ACCESS_DENIED）：{conv.get('message')}")
            print("    插件已正确抛出 403 + AI_GRAY_ACCESS_DENIED，且 classify 分类为 fatal 可正常解析；跳过实时对话/工具测试。")
            return 0
        assert not conv.get("__rpc_failed"), f"conversation 报错: {redact(conv)}"
    raw_sse = b"".join(state["stream_chunks"]).decode("utf-8")
    assert state["stream_status"] == 200, f"stream.head status = {state['stream_status']}"
    assert "data: [DONE]" in raw_sse, f"缺少 [DONE]: {raw_sse[-500:]}"
    texts, reasons, chunks_n = [], [], 0
    for line in raw_sse.splitlines():
        if not line.startswith("data:"):
            continue
        data = line[5:].strip()
        if data == "[DONE]":
            continue
        obj = json.loads(data)
        assert "error" not in obj, f"流内错误帧: {obj}"
        chunks_n += 1
        for ch in obj.get("choices", []):
            d = ch.get("delta") or {}
            if d.get("content"):
                texts.append(d["content"])
            if ch.get("finish_reason"):
                reasons.append(ch["finish_reason"])
    full_text = "".join(texts)
    assert chunks_n > 0 and reasons and full_text.strip(), f"流内容异常: text={full_text!r} reasons={reasons} sse={raw_sse[:400]}"
    print(f"[7] conversation 真实流式转发通过（模型={model_id}，SSE 帧={chunks_n}，finish_reason={reasons}）")
    print(f"    模型回复文本: {full_text.strip()[:200]!r}")

    # 8. 工具调用增量透传
    state["stream_chunks"] = []
    conv = rpc("conversation", {
        "provider": "joycode",
        "body": {
            "model": model_id,
            "messages": [{"role": "user", "content": "北京今天天气怎么样？请调用 get_weather 工具查询。"}],
            "tools": [{"type": "function", "function": {"name": "get_weather", "description": "查询天气", "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}}}],
            "tool_choice": "auto",
            "max_tokens": 256,
            "stream": True,
        },
    })
    if conv is not None:
        assert not conv.get("__rpc_failed"), f"工具调用报错: {redact(conv)}"
    raw_sse = b"".join(state["stream_chunks"]).decode("utf-8")
    tool_names, tool_args, t_finish = [], [], []
    for line in raw_sse.splitlines():
        if line.startswith("data:") and line[5:].strip() != "[DONE]":
            o = json.loads(line[5:].strip())
            for ch in o.get("choices", []):
                for tc in (ch.get("delta") or {}).get("tool_calls") or []:
                    fn = tc.get("function") or {}
                    if fn.get("name"):
                        tool_names.append(fn["name"])
                    if fn.get("arguments"):
                        tool_args.append(fn["arguments"])
                if ch.get("finish_reason"):
                    t_finish.append(ch["finish_reason"])
    print(f"[8] 工具调用测试通过：names={tool_names} args={''.join(tool_args)!r} finish={t_finish}")
    assert tool_names and tool_names[0] == "get_weather" and "tool_calls" in t_finish, f"工具调用未按预期返回: {t_finish} {tool_names}"

    # 9. DeepSeek reasoning_effort=none -> thinking.disabled 思考开关转换
    if "DeepSeek-V4.1-Flash-1017-agent" in [m["id"] for m in ml["models"]]:
        state["stream_chunks"] = []
        conv = rpc("conversation", {
            "provider": "joycode",
            "body": {
                "model": "DeepSeek-V4.1-Flash-1017-agent",
                "messages": [{"role": "user", "content": "只回复 OK"}],
                "reasoning_effort": "none",
                "max_tokens": 32,
                "stream": True,
            },
        })
        if conv is not None:
            assert not conv.get("__rpc_failed"), f"关闭思考测试报错: {redact(conv)}"
        raw_sse = b"".join(state["stream_chunks"]).decode("utf-8")
        assert "data: [DONE]" in raw_sse, raw_sse[-400:]
        print("[9] reasoning_effort=none（thinking.disabled）请求正常完成 ✔")

    print("\n全部端到端验证通过 ✔（所有断言基于真实打包的 joycode.wasm 执行）")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
