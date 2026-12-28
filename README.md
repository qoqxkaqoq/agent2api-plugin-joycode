# Agent2API · JoyCode 提供商插件

把京东云 **JoyCode**（JoyCoder 模型额度，彩网关 `https://api-ai.jd.com`）接入 **Agent2API** 的独立 WebAssembly（`wasm32-unknown-unknown`）提供商插件。

本插件由 magpie 社区的 [JoyCode 插件](https://github.com/magpie-community/plugins/tree/main/packages/joycode) 移植改写为符合 [Agent2API 插件开发规范](https://agent2api.dev/plugin-docs) 的 Rust WASM 沙箱插件，并对照本机安装的 **JoyCode 官方桌面客户端（0.8.18）** 源码核对了签名、请求头与登录回调协议。

> 维护者 / 二次开发：上游移植基线 commit、文件级逻辑对照表和宿主契约踩坑记录见 [AGENTS.md](AGENTS.md)。

## 功能

- **彩网关三协议转发**：按模型目录 `extJson.adapterType` 自动选择上游协议与 `functionId`：
  - `chat` → `chat_completions`（OpenAI Chat Completions）
  - `openai-response` / `responses` → `responses_completions`（OpenAI Responses）
  - `anthropic` → `anthropic_completions`（Anthropic Messages）
- **统一网关输出**：借助 Agent2API 宿主 `protocol.convert.v1` 把 Responses / Anthropic 请求与响应转换为标准 OpenAI Chat SSE，因此可直接用于 Agent2API 的 `/v1/chat/completions`、`/v1/responses` 与 Anthropic 客户端入口。
- **SSE 双层包裹还原**：自动增量还原 JoyCode Anthropic / Responses 网关额外的 `data: event: …` / `data: data: …` 包裹层（含跨分片截断处理、孤立 event 名清理、空响应检测、流提前中断报错）。
- **身份注入与灰度恢复**：自动注入 `userId`、`tenant`、`orgFullName` 与 `language: "UNKNOWN"`；遇到 `AI_GRAY_ACCESS_DENIED` 会强制刷新 `joycode_userInfo` 后重发一次（普通 403 不会误判为登录失效）。
- **Responses 兼容**：`store: false` 时移除 reasoning item 的 `rs_…` id；对 `GPT-6 Astra`、`GPT-6.1 Sol`、`GPT-6 Sol`、`GPT-5.6 Sol` 按实测表降级过低推理档位为 `low`。
- **按账号模型目录**：`models.refresh` 拉取 `joycode_modelList` 与 `plugin_config`（`billingRate` 倍率），同步上下文窗口（含已验证长上下文保守上限规则）、输出上限、工具/视觉能力与推理档位。
- **积分用量查询**：`usage.query` 通过 `get_newpoint_ide` 读取套餐名、各积分池已用/总量/剩余与「有效期至」日期（解析为中国时区当天 23:59:59 的到期时间，不会误显示为重置倒计时）。

## 登录方式（添加账号）

在 Agent2API → **添加账号** → 选择 **JoyCode**：

### 方式 1：浏览器登录（京东账号，支持扫码，自动回环回调）
自 `0.1.1` 起改用 Agent2API 官方 **托管回环登录**（`login.managed.v1` + `login.loopback.v1`）：
1. 点击 **浏览器登录**，Agent2API 主程序会在网关电脑的 `127.0.0.1` 随机高位端口自动开启临时监听器，并打开 `joycode.jd.com` 官方登录页。
2. 用京东账号登录（支持扫码）成功后，浏览器跳回 `http://127.0.0.1:<端口>/...?pt_key=...`，**由 Agent2API 主程序直接接住并返回成功回执页面**，不会再出现 `ERR_CONNECTION_REFUSED`。
3. 面板自动收到 `pt_key`，校验 `authKey` 并调用 `joycode_userInfo` 验证后自动保存账号，无需手动复制链接。界面也保留了手动粘贴回调地址的备用输入框（远程面板等场景可用）。

> 注意：`0.1.0` 旧版没有开启本地监听器，跳转 `127.0.0.1` 会报连接拒绝；请安装 `0.1.1` 或更新版本（若同 ID 旧版已安装，可在插件页先卸载旧版或用升级安装，并重新点一次「浏览器登录」——已打开的登录页里的旧 `authPort` 是无效端口）。

### 方式 2：粘贴 ptKey / auth.json
支持直接粘贴以下任意一种内容（也可点上传文件选择 `auth.json`）：
- 纯 `ptKey` 字符串；
- 本机官方客户端的 **`auth.json` 文件内容**（默认路径 `%USERPROFILE%\.joycode\auth.json`，插件自动提取 `tokens.access_token`、`tenant`、`login_type`）；
- 任意包含 `pt_key` 参数的登录回调 URL。

可选填 `tenant`（企业租户名，个人账号留空）与 `loginType`（默认 `PIN_JD_CLOUD`）。

> `ptKey` 等同账号密码，请勿外传。插件凭证只保存在 Agent2API 的 `secret` 中；网络请求白名单仅限 `https://api-ai.jd.com`。

## 插件设置（覆盖参数）

自 `0.2.0` 起，插件按官方桌面客户端（0.8.20 逆向核对）的请求形态发送：
- **对话正文**注入官方同款身份字段：`client: "JoyCode Desktop"`、`clientVersion`、`loginType`、`tenant`（原值）、`erp`、`userId`、`orgFullName`、`language`、`sessionId`、`gitRepository/gitBranch/projectName`、`osName`、`deviceId`、`client_metadata`、`conversationId/turnId`、`requestKind: "turn"`、`autoModel`。
- **请求头**：对话与查询请求带 `x-ms-client-request-id`（随机 UUID），`tenant` 头仅在含非 ASCII 时编码（官方 `xo()` 语义）；**不再**在对话请求发送 `X-JoyCode-Caller` / `X-JoyCode-IDE-Version`（官方仅每日积分发放时携带）。
- **每日积分发放**（`pointsGrant`，默认开启）：登录成功与每天第一条消息时按官方形态调用 `points_grant`（body `{}`，携带 `X-JoyCode-Caller: IDE` 与 `X-JoyCode-IDE-Version: <clientVersion>`），按账号按天去重。
- **逐动作上报**（`logHistory`，默认关闭）：按官方 `chatQ` 动作形态上报 `log_history`（含问题内容与主机名，出于隐私考虑默认关闭，可自填 `computerName`）。

在插件设置页可调整（无需改代码重新编译）：
- **官方客户端版本**（`clientVersion`）：默认 `0.8.20`；注入请求体 `clientVersion` 并作为 points_grant 的 `X-JoyCode-IDE-Version`。
- **客户端 osName**（`osName`）：默认 `win32 x64 10.0.26100`（官方取 `${platform} ${arch} ${release}`）。
- **每日积分发放**（`pointsGrant`）：默认开启。
- **逐动作上报**（`logHistory`）：默认关闭；开启后建议同时设置 `computerName`。
- **上报主机名**（`computerName`）：默认 `DESKTOP-JOYCODE`，仅 log_history 使用。
- **彩网关签名 Key**（`signKey`）：默认 `0691a3f0b37b4a85aeb63ad0fc7db3ed`（客户端内嵌公开协议常量，非密钥）。
- **压平 Chat 多轮消息**（`flatten`）：默认关闭。仅在上游拒绝多轮/工具正文时开启，开启后会丢失工具调用，只适合纯文本对话。

## 构建与打包

环境要求：
- Rust 1.88+ 及 `wasm32-unknown-unknown` target（`rustup target add wasm32-unknown-unknown`）
- Python 3.9+（打包脚本 `pack.py`）

```bash
# 自动拉取官方 agent2api-wasm-sdk git 依赖并编译打包
python pack.py

# 或使用本地已拉取的 Agent2Providers 仓库内 SDK
python pack.py --sdk-path ../Agent2Providers/wasm/sdk
```

生成文件（位于 `dist/`）：
- `agent2api-wasm-joycode-0.2.0-wasm32-unknown-unknown.zip`
- `agent2api-wasm-joycode-0.2.0-wasm32-unknown-unknown.zip.sha256`

### 从 GitHub 安装

仓库已按官方社区规范发布到：<https://github.com/qoqxkaqoq/joycode>（Topic `agent2api-plugin`）。

- **仓库直装**：在 Agent2API 的 **插件 → 更多操作 → 从 GitHub 仓库安装插件…** 输入 `qoqxkaqoq/joycode` 即可自动读取最新正式 Release。
- **本地文件安装**：从 [Releases](https://github.com/qoqxkaqoq/joycode/releases) 下载 `agent2api-wasm-joycode-<版本>-wasm32-unknown-unknown.zip`，然后 **插件 → 更多操作 → 从文件安装**。

### 安装到 Agent2API（本地构建 zip）

1. 打开 Agent2API → **插件** → **更多操作** → **从文件安装…**。
2. 选择上面生成的 `.zip` 包，确认权限与域名白名单（`https://api-ai.jd.com`）后安装。
3. 前往 **添加账号** 添加 JoyCode 账号，然后点 **刷新模型** 并做模型测试。

> `wasm.json` 中 `verified` 目前保持 `false`（官方规范要求真实宿主界面全链路验收后才标 true）。在 Agent2API 界面里实测通过后，可自行改为 `true` 重新打包。

## 测试

- 原生 Rust 单元测试（签名、URI 编码、凭据解析、SSE 拆包、有效期解析）：
  ```bash
  cargo test --lib
  ```
- 本地 `wasmtime` 沙箱 + 真实网关端到端测试（`scripts/e2e_sim.py`，不打印票据）：
  ```bash
  pip install wasmtime
  python pack.py
  python scripts/e2e_sim.py --model GLM-5.3-agent
  ```
  覆盖：沙箱导入导出契约（无 WASI）、`init`/`provider.info`/`auth.methods`、`account.normalize`（实测 `joycode_userInfo`）、浏览器登录状态机（CSRF 校验）、`models.refresh`/`models.list`、`usage.query`、`conversation` 真实流式输出。

## 已验证范围与已知限制

- 已验证：Rust 单元测试 10/10 通过；编译打包后的 `joycode.wasm` 在 `wasmtime` 沙箱内用真实账号跑通 `userInfo`、浏览器登录状态机（含 CSRF 拦截）、`classify` 封闭四档契约、5 个在线模型同步、积分查询；5 个 Chat 模型（GLM-5.3-agent、Kimi-K3.1-agent、DeepSeek-V4.1-Flash-1017-agent、Qwen-3.8-Max-agent、MiniMax-M3-agent）均曾真实流式返回正常文本与 `stop` 结束；另实测通过 `tool_calls` 流式工具调用（正确返回函数名、参数增量与 `tool_calls` 结束原因）及 `reasoning_effort: "none"` 关闭思考转换。
- `0.1.3` 起错误分类严格按宿主 `ErrorClass` 四档返回；若上游返回 `403 AI_GRAY_ACCESS_DENIED（访问受限，请联系管理员开通）`，表示 **JoyCode 服务端当前拒绝该账号/租户的模型调用权限**（非 ptKey 过期，也不是积分耗尽），插件会原样透出该原因，需前往 JoyCode 开通对应模型权限或联系管理员/稍后重试。
- `anthropic` 与 `openai-response` 上游协议已实现完整逻辑（依赖宿主 `protocol.convert.v1`），但本机测试账号当前模型目录只返回 Chat 类模型，尚未在真实 Anthropic / Responses 上游模型上跑通，首次使用时建议在 Agent2API「模型测试」里验证对应模型。
- `ptKey` 无自动续期接口，票据失效后在账号页重新登录即可。
- 本插件为非官方适配，与京东、Agent2API、magpie 官方无隶属关系。代码采用 MIT 许可；`agent2api-wasm-sdk` 采用 AGPL-3.0-only 许可，发布静态链接后的二进制分发请遵守 AGPL-3.0 要求。
