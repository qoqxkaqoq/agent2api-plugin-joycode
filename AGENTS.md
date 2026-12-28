# AGENTS.md — 维护与上游对照指南

本文件供后续维护者（人类或 AI Agent）快速定位本插件的来源、逻辑对应关系和平台契约。**修改上游协议映射或升级依赖前请先阅读本文。**

---

## 1. 项目血缘：从哪个项目移植

### 1.1 主移植来源（业务与协议逻辑）

- **上游仓库**：[`magpie-community/plugins`](https://github.com/magpie-community/plugins)
- **上游目录**：[`packages/joycode`](https://github.com/magpie-community/plugins/tree/main/packages/joycode)
- **上游包名**：`@magpie-community/opencode-joycode-auth`（OpenCode / magpie 插件）
- **移植基线（已逐字节比对核对）**：
  - 目录最近提交：`3b7ec6c4832444c4da37bf3a65a1ed2190fd940e`（2026-12-22，对应 `package.json` 版本 **`0.2.15`**，该提交仅改动 `opencode2.mjs`）。
  - 核心逻辑文件 `packages/joycode/index.mjs` 的最近改动提交：`1af4047151d52344b8a04d6285c07904f4574410`（v0.2.14，2026-12-17）。本次移植拉取的本地副本与上游上述 `index.mjs` / `package.json` 哈希完全一致。
- **许可与商标**：上游代码 MIT 许可（本仓库 `LICENSE` 保留 MIT 声明）。本仓库是移植改写，与京东、magpie、Agent2API 官方无隶属关系；JoyCode 商标/图标归权利人所有。

> 为什么不是改一行语言适配：magpie 插件是 Node/Bun 运行时里的 JS 钩子（直接改 OpenAI/AI SDK `fetch`），而 Agent2API 第三方提供商插件是 **`wasm32-unknown-unknown` Rust WASM 沙箱包**（ABI 1，通过 `agent2api-wasm-sdk` 调用宿主 `http` / `chat.stream` / `protocol.convert` 能力）。因此逻辑按模块重新实现为 Rust，不能直接把 `index.mjs` 放进 zip。

### 1.2 官方客户端逆向核对来源（验证协议与登录参数）

- **客户端**：京东 JoyCode 桌面客户端 **`0.8.18`**（Windows，Electron；注意 `0.8.18` 不是旧版 VS Code 内核 JoyCoder IDE，但底层仍走同一个彩网关）。
- **解包位置**（安装目录下）：`%LOCALAPPDATA%\Programs\JoyCode\resources\app.asar` -> 解包后 `dist/main.js`（`package.json` `"version": "0.8.18"`）。
- **`main.js` 关键代码锚点（混淆变量名随版本可能变，可用右侧特征串 grep）**：
  | 特征串 / 锚点 | 作用 |
  |---|---|
  | `$vt="joycode_ide"`、`Bvt="0691a3f0b37b4a85aeb63ad0fc7db3ed"` | 彩网关 `appid` 与公开 HMAC-SHA256 签名常量（另有一份 `pFt`/`hFt` 副本） |
  | `Pr={responses:{...functionId:"responses_completions"}...}` | 全部 `functionId` 常量表（含 `joycode_modelList`、`joycode_userInfo`、`get_newpoint_ide`、`plugin_config`、`points_grant` 等） |
  | `function sn(`、`function Hvt(` | 签名 URL 构造函数 `sn`：取 `appid/functionId/t` + 额外参数按 key 排序去重，非空 value 用 `&` 连接，HMAC-SHA256 hex 放进 `sign` query；`t` 为毫秒时间戳 |
  | `function qf(`、`function Ks(` | `loginType` 取值（`login_type` -> 默认 `"PtKey"`；但本机登录态里 `login_type` 为 `PIN_JD_CLOUD`）与票据读取优先级 |
  | `"X-JoyCode-Caller":"IDE"`、`"X-JoyCode-IDE-Version"` | **仅 points_grant 携带**（`login_points_grant_request` 处）；对话/查询请求不带（0.8.20 逆向更正：早期版本曾认为对话必需） |
  | `su="JoyCode Desktop"` | 对话正文 `client` 常量（`src/settings.rs` `DESKTOP_CLIENT`） |
  | `function g1t(` | 官方对话身份字段注入：`client`/`clientVersion`（semver.coerce 兜底 "0.0.0"）/`loginType`/`tenant`（原值）/`erp`/`userId`/`orgFullName`/`language:"UNKNOWN"`/`sessionId`/`gitRepository`/`gitBranch`/`projectName`/`osName`/`deviceId`/`client_metadata`/`conversationId`/`turnId`/`requestKind`/`autoModel`；`src/chat.rs` `inject_desktop_identity` |
  | `function a1t(` | conversationId=threadId、turnId=rootTurnId??turnId（缺则 randomUUID）、requestKind 默认 "turn"、autoModel 布尔 |
  | `function I1e(` | client_metadata 透传；sessionId=metadata.session_id、deviceId=metadata["x-codex-installation-id"]、osName=`${platform} ${arch} ${release}`（截 128） |
  | `de["x-ms-client-request-id"]=re.upstreamRequestId()` | 对话请求带随机 UUID（`t6` 构造器 `requestId=(0,No.randomUUID)()`），**不是** pid-序号-时间戳 |
  | `function Mrr(` | log_history 正文：osName/ideaVersion(`joycode-desktop <ver>`)/pluginVersion(`joycode-desktop-<ver>`)/computerName/computerDomain/client/loginErp/user/userToken/projectName/actionType(`chatQ`)/question/startTime/endTime/consumeTime；头带 `cookie: pt_key=<ptKey>` |
  | `headers:{accept:"application/json",ptKey,…,"x-ms-client-request-id":(0,_8e.randomUUID)()}` | 查询类（tokenUsage / web_search 等）请求头基线 |
  | `"X-JoyCode-Caller":"IDE"` 于 points_grant | `X-JoyCode-IDE-Version` 值为客户端当前版本（非 0.7.0）；body 固定 `{}`；登录时 + 每天第一条消息各一次，本地按天去重 |
  | `async function M0e(` | 官方桌面登录：本机起 HTTP 服务，授权 URL 为 `https://joycode.jd.com/login/?ideAppName=JoyCode&fromIde=ide&redirect=0&authPort=<port>&authKey=<48位hex>`，回调在根路径 `/?authPort&authKey&pt_key&loginType&tenant&isColor...` |
  | `function Dvt(` | 回调参数落盘规则：`tokens.access_token` 和 `tokens.refresh_token` 写入的都是 query 里的 `pt_key`；`login_type` 默认取回调 `loginType` 否则 `"PtKey"` |
- **本机登录态文件**：`%USERPROFILE%\.joycode\auth.json`（即 `C:\Users\<用户>\.joycode\auth.json`）。
  - 关键字段：`tokens.access_token`（即 `pt_key`）、`color_base_url`（彩网关地址，实测 `https://api-ai.jd.com/`）、`tenant`、`login_type`（实测 `PIN_JD_CLOUD`）、`userName`、`userId`。
  - 插件 `account.extract_credential` 直接支持粘贴/上传此文件 JSON，自动提取上述字段。**不要在测试或日志中打印完整票据值。**

### 1.3 目标平台宿主与 SDK 参考

- **Agent2API 插件开发官网文档**：<https://agent2api.dev/plugin-docs>（SPA 页面，正文内嵌在 `/assets/index-*.js` 的 `JSON.parse(...)` 文档数组里；`plugin-publish` 等页面对应其中 `plugin-*` id）。
- **Agent2API 主程序源码**：[`aimod-cc/Agent2API`](https://github.com/aimod-cc/Agent2API)（核对时间为 2026-12-25 `main`）。核对宿主契约时必须看源码，不要只看官网最小骨架（骨架示例中 `token.ensure` 等返回形状与 `rpc.rs` 实际解析不一致，已踩过坑）。
  - 重点文件：
    - `desktop-tauri/src-tauri/server/src/server/core/plugin_host/rpc.rs`（`token.ensure`/`token.refresh` 的 `ensure_access_token`/`refresh_access_token` 强制 `.as_str()`；`token.expiring` 强制 `.as_bool()`；`refresh_models` 对 WASM 返回值的 `count`/`meta.remote`/`meta.refreshed_at` 校验；`forward_conversation` 恒传 `stream: true`）。
    - `.../core/plugin_host/wasm/services.rs`（`catalog.get` 只要求 `catalog.v1`；`lock.acquire` 要求账号上下文；`settings.get` 直接返回设置值本身）。
    - `.../core/plugin_host/wasm/host.rs` 与 `public_view.rs`（`account.identity` 字符串 ≤512；`public` 视图不得包含 `secret` 的受保护字符串；`tokenTail` ≤ 6 字符）。
    - `.../core/login/managed.rs`、`managed/call.rs`、`managed/step.rs`、`managed/loopback.rs`、`managed_policy.rs`、`plugin_host/wasm/managed.rs`（托管登录状态机与 `custom_loopback_profiles` 校验规则）。
- **官方 WASM SDK 与参考插件**：[`ProvidersPlugin/Agent2Providers`](https://github.com/ProvidersPlugin/Agent2Providers)
  - `wasm/sdk`：Rust crate `agent2api-wasm-sdk`（本仓库 `Cargo.toml` 通过 git 依赖引用）。
  - 参考范例：`wasm/zcode/src/chat.rs`（`protocol.convert` + 流式 `Output` 缓冲写法）、`wasm/commandcode/src/account.rs`（`normalize`/`view`/`token.ensure` 返回形状）、`wasm/astudio/src/payload.rs`（`protocol::request("responses", ...)` 参数转换写法）。

---

## 2. 文件级对应关系（上游 ↔ 本仓库）

上游行号基于 `packages/joycode/index.mjs`（commit `1af40471` / v0.2.14，共约 1279 行）：

| 上游 `packages/joycode/index.mjs` 模块/函数 | 本仓库位置 | 说明 / 移植差异 |
|---|---|---|
| `SIGN_KEY`、`APPID`、`FUNCTION_IDS`、`LOGIN_TYPE`（L27–L77） | `src/gateway.rs` 常量、`src/settings.rs` | 硬编码环境变量 `JOYCODE_SIGN_KEY` 改为插件设置 `signKey`；`ideVersion` 已被 `clientVersion` 取代（0.2.0 起对齐官方：对话不带该头，仅 points_grant 带，值为 clientVersion） |
| `VERIFIED_CONTEXT_LIMITS`、`accountContext`（L54–L65、L209–L216） | `src/models.rs` 同名常量、`context_limit` | 保留实测窗口与 `contextWindowByPlatform["JoyCode Desktop"]` 向下取整 10 万逻辑 |
| `signQuery` / `buildGatewayUrl`（L130–L146） | `src/gateway.rs` `signed_url_at` / `gateway_url` | 改为每次请求现算时间戳与 HMAC-SHA256 hex（`hmac`+`sha2` crate），时间源 `sdk::now()`（毫秒） |
| `IDE_HEADERS`、`buildGatewayHeaders`（L152–L163） | `src/gateway.rs` `gateway_headers`/`query_headers`/`points_grant_headers`/`log_history_headers` | 对话/查询头带 `x-ms-client-request-id`（UUID），`tenant` 头按官方 `xo()`（仅含非 ASCII 才 `encodeURIComponent`）；points_grant 头带 `X-JoyCode-Caller: IDE` 与 `X-JoyCode-IDE-Version: <clientVersion>`；log_history 头带 `cookie: pt_key=…` |
| `modelExtJson`、`adapterProtocol`、`reasoningEfforts`、`reasoningVariants`、`applyChatThinking`（L165–L207） | `src/models.rs` `ext_json`/`adapter_protocol`/`efforts_of`、`src/chat.rs` `apply_chat_thinking` | 上游把协议交给 AI SDK npm 包，本仓库统一转成 OpenAI Chat SSE 输出，Responses/Anthropic 上游通过宿主 `protocol::request` 和 `protocol::Converter` 转换 |
| `LOW_EFFORT_FALLBACKS`、`withoutUnstoredReasoningIds`（L46–L51、L253–L264） | `src/chat.rs` `build_payload` | Responses `store != true` 时去 `input` 中 `type=="reasoning"` 的 `id`；指定 GPT 模型 `none`/`minimal` -> `low`（规则与上游一致） |
| `flattenMessages` / `flattenBody`（L270–L326） | `src/chat.rs` `flatten_chat` | 上游 `plugin options {flatten:true}` 改为插件设置 `flatten`（布尔，默认关） |
| `browserLogin`（L343–L441） | `src/login.rs`（整体重写为托管回环） | 上游自己起 Node HTTP server 等回调；WASM 不能开 socket，改用宿主托管 loopback（见第 4 节），回调 URL 根路径解析 `pt_key` 并核对 `authKey` |
| `gatewayFailure`、`isSuccessfulJson`（L460–L500） | `src/chat.rs` `probe_response` / `valid_nonstream_json` / `errors.rs` | 在 `probe_response` 先窥探正文前缀，兼容上游 HTTP 200 + `text/event-stream` 头却返回裸 JSON 错误的情况；非流式成功 JSON 兜底压成单个 chat SSE 帧 |
| `normalizeAnthropicSse`（L515–L571） | `src/sse.rs` `JoySseDeframer`（通用还原器） | 把 `data: event: ` / `data: data: ` 拆行还原成标准 `event:` / `data:`，吞掉两者间空行；与 Responses 共用行级状态机 |
| `normalizeResponsesSse`（L579–L830） | `src/sse.rs` + `src/chat.rs` 帧循环 | 还原包装层后：检测 `FAILED_RESPONSE`、`response.failed`/`error`（`errors::failed`）、`response.completed` 空 output 拒绝、`[DONE]` 不替代缺失终止事件；终止事件交 `protocol::Converter` 转 chat SSE |
| `normalizeResponse`（L832–L909） | `src/chat.rs` `probe_response` / `consume_stream` | 401/失效映射 `Error.code = "joycode_auth_expired"`（宿主据此标重登），普通 403 不标重登 |
| `fetchAccountData`（L913–L940） | `src/gateway.rs` `post_data` | 检查 HTTP 状态、`code != 0`、`error` 非空，返回 `data ?? value` |
| `expiryUntil` / `quotaFromData`（L949–L1001） | `src/usage.rs` `expiry_until_ms` / `report_from_data` | 日期解析为北京时间当天 23:59:59（UTC 15:59:59）毫秒时间戳，映射到 `windows[].expiresAt` 和 `subscription.expiresAt`，**绝不写 `resetsAt`**；积分池设 `aside: true`（不相加、不按 100% 锁死账号）；同时输出 `credits` 数组 |
| `multiplier` / `billingScene` / `accountModels`（L1003–L1078） | `src/models.rs` | 同步 `billingRate`（`excludeTenants` 与租户过滤保留）、`maxInputTokens`/`maxOutputTokens`/`supportsToolCall`/`supportsImages`/`reasoningLevels`；额外把 `protocol` 与 `reasoning` 存进 `state.v1` `Scope::Account` 缓存供 `conversation` 按模型查上游协议（对应上游 `chatThinkingByAccount` 的作用，但跨 WASM 调用持久化） |
| `JoyCodeAuthPlugin` 内 `auth.loader` / `fetch` / `usage`（L1082–L1261） | `src/chat.rs` `forward` + `src/account.rs` `identity_info` | `userId`/`tenant`/`orgFullName` 身份缓存 30 分钟于 `Scope::Account` state；`AI_GRAY_ACCESS_DENIED` 时强制刷新 `joycode_userInfo` 后重发一次；三协议统一补 `language: "UNKNOWN"` |

> 上游根目录的 `opencode.mjs` / `opencode2.mjs` 只是 OpenCode 插件导出格式适配层（`{ id, server }` 包装），协议无关，未移植。

---

## 3. 网关协议不变量（改动需有实测依据）

- 网关 URL：`POST https://api-ai.jd.com/api?appid=joycode_ide&functionId=<fid>&t=<ms>&sign=<hex>`（`wasm.json` `origins` 白名单仅 `https://api-ai.jd.com`，新增域名必须先加白名单）。
- 三协议 `functionId` 映射：
  - Chat → `chat_completions`
  - OpenAI Responses → `responses_completions`
  - Anthropic Messages → `anthropic_completions`
- 查询类 `functionId`：`joycode_userInfo`（POST `{}`）、`joycode_modelList`（POST `{}`）、`plugin_config`（POST `{"sceneType":"billingRate"}`）、`get_newpoint_ide`（POST `{}`）。
- 请求头（0.2.0 对齐官方 0.8.20）：`ptKey`、`loginType`（默认 `PIN_JD_CLOUD`）、`tenant`（非空才带；官方 `xo()` 语义：仅含非 ASCII 才 encodeURIComponent）、`x-ms-client-request-id`（随机 UUID）。对话与查询请求**不带** `X-JoyCode-Caller` / `X-JoyCode-IDE-Version`（官方仅 points_grant 携带）。**不要**把上游 Authorization / x-api-key 透传上去。
- 身份注入（0.2.0 对齐官方 g1t）：三协议正文顶层注入 `client: "JoyCode Desktop"`、`clientVersion`、`loginType`、`tenant`（原值不编码）、`erp`、`userId`、`orgFullName`、`language: "UNKNOWN"`、`sessionId`、`gitRepository`/`gitBranch`/`projectName`（无工作区为空串）、`osName`、`deviceId`（账号派生稳定 UUID）、`client_metadata: {}`、`conversationId`/`turnId`（每请求 UUID）、`requestKind: "turn"`、`autoModel: false`。缺少身份字段上游会返回灰度门禁拒绝。
- 伴生调用（0.2.0）：`points_grant` 登录时 + 每天第一条消息各一次（body `{}`，按账号按北京时间天去重，失败静默）；`log_history` 可选开启（默认关闭，发送问题内容与主机名，隐私考量）。`tokenUsage`/`web_search`/`autoModelDecision` 为官方用户主动触发的功能调用，插件未实现（非每请求伴生）。

---

## 4. 已踩过的宿主契约坑（重要，勿回退）

以下每一条都对照了 `aimod-cc/Agent2API` 主程序源码或用户实测报错，改动前务必核对对应源码：

1. **`token.ensure` / `token.refresh` 必须返回字符串**（`src/lib.rs` 返回 `account::pt_key(...)`，即 `ptKey`）。
   - 反例：返回 `secret` JSON 对象会触发主程序 `rpc.rs` `ensure_access_token` 报 **502「插件返回的 token 不是字符串」**，表现为「模型测试未通过」。`token.expiring` 必须返回布尔值。
2. **`models.refresh` 返回格式**：
   - 使用 `sdk::catalog::refreshed(models)`（含 `refreshed:true`、`count`、`models`、`meta:{remote:true, refreshed_at:<ms>}`）。
   - 主程序要求 `count == models.len()` 且 `meta.remote == true`；模型 `id` 非空。
   - 不要在本插件里声明 `catalog.accounts.v1` 除非同时实现按账号权限目录语义（声明后会激活主程序 `wasm::catalog::ensure` 按账号模型权限门拦截对话；当前刻意只用 `catalog.v1`，由宿主 `rpc_cache` 聚合全局目录）。
3. **账号元数据校验**（`account.normalize` 与托管登录 `done` 中的 `account` 都会过）：
   - `identity` 必须是非空字符串（≤512，声明了 `accounts.identity.v1` 时强制检查）。
   - `secret` 存票据；`public` 里严禁出现 `secret` 中受保护字段的字符串值；`tokenTail` 字段长度必须 ≤ 6 字符（当前取尾 4 位）。
   - 手工表单 `type: "api"` 的 prompt `key` 不要用 `credentialJson` 等名字，否则 SDK `prepare_methods` 会把按钮标题覆盖成「导入凭据文件」；我们用 `token` 并显式声明 `file` 上传配置。
4. **浏览器登录必须走托管登录（`0.1.1` 起）**：
   - `wasm.json` 声明 `login.managed.v1`、`login.loopback.v1` 和 `managed_login`（`methods: [0]`）。主程序 `api/session.rs` 依据 `adapter.supports_managed_login(methodIndex)` 路由进 `core/login/managed`，普通登录路径会被 `guard_ordinary` 拒绝。
   - `custom_loopback_profiles` 校验规则（`managed_policy.rs`，字段 `deny_unknown_fields`）：
     - `require_state: false` 时**禁止**写 `state_param` 字段，且 `ports` 必须严格为 `[0]`。
     - `redirect_in_query: false` 时**禁止**写 `redirect_param` 字段（否则不校验授权 URL 上的 `redirect_uri`，适配 JoyCode 的 `authPort` 参数）。
     - `code_param: "pt_key"`（回调直接校验 `pt_key` 非空）；`path: "/"`、`host: "127.0.0.1"`；`authorization_origins: ["https://joycode.jd.com"]`；`method: 0`。
   - 插件方法时序要求（`managed.rs` `invoke_inner` 硬校验）：
     - `login.start`：先 `managed::context()` 拿 `interaction`（即 `expected`）与 `flow` → `managed::open_loopback` → 用回调端口构造 JoyCode 登录 URL → `managed::publish_browser` → **返回 `{ "flow": ctx.flow }`**（缺 `flow` 或未 publish 都会报 502）。
     - `login.callback`：**第一步必须调 `managed::take_input()`** 消费材料（不消费会被主程序以「插件未消费当前可信登录材料」拒掉），材料结构为 `{"url": 完整回调URL}`（手动粘贴路径也是 `{url}`）→ 解析/验票后返回 `{"state":"done","account":{identity, public, secret, desktop:false}}`；失败返回 `{"state":"failed","message":...}`（宿主会终止本次登录任务并展示该 message）。
     - `login.poll`：返回 `{"state":"pending","hint":"..."}` 即可，**不要**在 `poll` 里返回 `done`（回调完成统一由监听器或手动提交触发的 `login.callback` 完成）。
5. **`classify` RPC 返回 `proto::ErrorClass` 封闭四档（`0.1.3` 修复）**：
   - 主程序 `plugin_host/rpc.rs` `classify_error_async` 会执行 `serde_json::from_value::<proto::ErrorClass>(value)`（定义在 `crates/provider-protocol/src/chat.rs`：`#[serde(tag = "kind", rename_all = "snake_case")]`）。
   - **只允许 4 个 `kind`**：`quota_limited` / `token_expired` / `content_blocked` / `fatal`。所有变体都必须带非空 `message`；除 `token_expired` 外还必须带合法 `status`（u16）。`reset_at`、`upstream_code` 为可选字段。
   - 反例：返回 `{kind:"unsupported", retryable:false}`（或 `auth` / `rate_limit` / `bad_request` / `upstream`）会触发 **`插件返回的错误分类无法解析：unknown variant 'unsupported'`**，把真实上游错误彻底吞掉。`retryable` 字段不属于该枚举。
   - 主程序传给 `classify` 的 `body`（非 strict 插件的 `forward_conversation` / `classify_inband_stream_error`）形如：
     `{ "message": "...", "code": <数值 upstream_code 或 null>, "providerCode": "<字符串错误码>", "upstreamCode": <i64|null>, "resetAt"?: <ms> }`。
     字符串业务码在 **`providerCode`**（如 `AI_GRAY_ACCESS_DENIED`），不在 `code`（`code` 是数值或 `null`）。`gateway::is_gray_denied` 因此必须同时检查 `providerCode`。
   - 注意区分：`metadata()` 里 `error_rules::attach` 的 `error_classifications`（`class("rate_limit"|"auth"|"bad_request", ...)`）是路由面板的策略规则格式，**不是** `classify` RPC 的返回类型，两套 `kind` 不能混用。
   - 上游灰度门禁 `AI_GRAY_ACCESS_DENIED` 的实测形态（2026-12-25 复现）：HTTP **200** + `Content-Type: text/event-stream`，正文却是**不带换行、无 `data:` 前缀的裸 JSON** `{"error":{"code":"AI_GRAY_ACCESS_DENIED","message":"访问受限，请联系管理员开通"}}`。插件在 `chat::probe_response` 对首字符为 `{` 的响应读完整 JSON 交给 `errors::failure` 归一为 HTTP 403 + code `AI_GRAY_ACCESS_DENIED`，`forward` 强制刷新一次 `userInfo` 重试；二次仍拒则经 `classify` 返回 `fatal`（status 403）原样透出文案，**不要**把普通 403 当 `token_expired`（ptKey 未过期，403 也不代表登录失效）。
6. **版本与打包一致性**：
   - `Cargo.toml` `version` 与 `pack.json` `version` 必须一致。
   - 改 `pack.json`（包括 `homepage`）或 `wasm.json` 后**必须重新执行 `pack.py`**，保证 Release zip 内嵌清单与 git tag 根目录清单完全一致（社区巡检会比对）。

---

## 5. 构建、测试与发布规范

### 常用命令

```bash
# 1. 原生单元测试（纯函数测试，无需真实 token）
cargo test --lib

# 离线/本地 SDK 调试（避免 git 拉取慢）：
cargo test --lib --config 'patch."https://github.com/ProvidersPlugin/Agent2Providers.git".agent2api-wasm-sdk.path="../Agent2Providers/wasm/sdk"'

# 2. 编译并打包到 dist/（自动写同格式 .sha256，与官方 build.mjs 格式一致）
python pack.py
# 使用本地 SDK：
python pack.py --sdk-path ../Agent2Providers/wasm/sdk

# 3. 沙箱端到端测试（scripts/e2e_sim.py，依赖 Python 包 wasmtime）
# 默认读取 %USERPROFILE%\.joycode\auth.json 真实账号请求官方彩网关；
# 包含 token.ensure/refresh/expiring 返回类型断言、models.refresh 契约断言、托管登录状态机模拟。
# 注意：会真实消耗极少量积分（max_tokens 很小）；所有打印日志已对 pt_key 打码。
python scripts/e2e_sim.py --model GLM-5.3-agent
```

### 发布到 GitHub（遵循 <https://agent2api.dev/docs?section=plugins&page=plugin-publish>）

- 仓库：`https://github.com/qoqxkaqoq/joycode`（公开、未归档，Topic 固定包含 **`agent2api-plugin`**）。
- 提交身份：`git config user.name` 应为 `qoqxkaqoq`，邮箱用 GitHub 账号 noreply（`qoqxkaqoq@users.noreply.github.com`）。
- 发布步骤：
  1. 同步升级 `pack.json` 与 `Cargo.toml` 的 `version`（语义化版本，如 `0.1.3`）。
  2. `python pack.py` 生成 `dist/<pack.id>-<version>-wasm32-unknown-unknown.zip` 和 `.sha256`，并用 `scripts/e2e_sim.py` 跑通。
  3. 提交（`git add` 注意忽略 `target/`、`dist/`、`*.wasm`、`__pycache__/`）、打 tag `v<version>`（如 `v0.1.3`）并 push 分支与 tag。
  4. 用 `gh release create v<version> dist/<zip> dist/<zip>.sha256 --repo qoqxkaqoq/joycode --title "v<version>" --notes-file <notes>` 创建**正式** Release（禁止 `--draft` 或 `--prerelease`）。

### 当前版本与未验证边界

- `0.1.0`：初版移植（非托管 `manualCallback` 登录导致 `127.0.0.1` 报 `ERR_CONNECTION_REFUSED`；`token.ensure` 返回对象导致测试报 token 非字符串）。
- `0.1.1`：登录改为托管 loopback 自动回调；`token.ensure` 问题仍存在。
- `0.1.2`：修复 `token.ensure`/`token.refresh` 返回 `ptKey` 字符串，`pack.json` `homepage` 指向本仓库。
- `0.1.3`：修复 `classify` 误返回自造 `kind`（`unsupported`/`auth` 等）导致宿主反序列化失败；改为 `ErrorClass` 封闭四档并识别宿主 `providerCode`；`attach` 去掉 403 的 `unsupported` 规则；`probe_response` 对以 `{` 开头的 `text/event-stream` 裸 JSON 错误读全解析。
- `0.2.0`（当前）：对齐官方桌面客户端 0.8.20（安装包 `JoyCode-Installer-windows.exe` 解包 `app.asar`→`dist/main.js` 逆向核对）：对话正文按官方 `g1t()` 注入全量身份字段；请求头改为 `x-ms-client-request-id`（UUID）+ `xo()` 语义 tenant 编码，对话不再带 `X-JoyCode-*`；新增 `points_grant`（登录 + 每日首条消息，默认开）与可选 `log_history`（默认关）伴生调用；设置项 `ideVersion` 由 `clientVersion`（默认 0.8.20）取代，新增 `osName` / `computerName`。
- `wasm.json` 的 `verified` 保持 `false`：本账号 `joycode_modelList` 只返回 Chat 类模型，`anthropic_completions` 与 `responses_completions` 逻辑已移植但**尚未在真实 Anthropic / Responses 上游模型上跑通**，且需在 Agent2API 宿主界面完成最终验收后才改为 `true`。
