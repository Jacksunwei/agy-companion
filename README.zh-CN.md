<p align="center">
  <img src="https://raw.githubusercontent.com/Jacksunwei/agy-companion/main/plugin/assets/logo.svg" width="88" height="88" alt="Antigravity Companion logo" />
</p>

<h1 align="center">Antigravity Companion</h1>

<p align="center">
  <strong>轻量、纯本地的 Rust 插件，让 Google Antigravity（<code>agy</code>）更强更好用：接更多模型、省主模型额度、装上就能看实时用量。</strong><br />
  在 Antigravity 原生模型选择器里直接接入你的 <strong>ChatGPT</strong>（OpenAI Codex）、<strong>Ollama Cloud</strong>、<strong>本地 Ollama</strong>、<strong>OpenRouter</strong>、<strong>OpenCode Go</strong> 和 <strong>Gemini API</strong>，和内置模型放一起随时切；用 <code>/lead-worker</code> 配合只读 MCP（<code>provider_status</code>）实时查额度，把编码和跑测试分给低成本 Worker 省下高阶额度；不管接没接外部账号，上下文占用、Prompt 缓存命中、剩余额度和费用一目了然。
</p>

<p align="center">
  <a href="https://github.com/Jacksunwei/agy-companion/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" alt="License: Apache-2.0" /></a>
  <a href="https://www.npmjs.com/package/agy-companion"><img src="https://img.shields.io/npm/v/agy-companion.svg" alt="npm version" /></a>
  <a href="https://pypi.org/project/agy-companion/"><img src="https://img.shields.io/pypi/v/agy-companion.svg" alt="PyPI version" /></a>
  <a href="https://github.com/Jacksunwei/agy-companion/blob/main/Cargo.toml"><img src="https://img.shields.io/badge/Rust-2024%20%7C%20forbid%28unsafe__code%29-orange.svg" alt="Rust 2024 forbid(unsafe_code)" /></a>
  <img src="https://img.shields.io/badge/binary-one%20static%20native%20executable-orange.svg" alt="One static native executable" />
  <img src="https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey.svg" alt="Platforms: macOS, Linux, Windows" />
  <a href="https://github.com/Jacksunwei/agy-companion/actions/workflows/ci.yml?query=branch%3Amain+event%3Apush"><img src="https://github.com/Jacksunwei/agy-companion/actions/workflows/ci.yml/badge.svg?branch=main&amp;event=push" alt="CI status on main" /></a>
  <a href="https://github.com/Jacksunwei/agy-companion/blob/main/CONTRIBUTING.md"><img src="https://img.shields.io/badge/PRs-welcome-brightgreen.svg" alt="PRs Welcome" /></a>
</p>

<p align="center">
  <a href="https://github.com/Jacksunwei/agy-companion/blob/main/README.md">English</a> ·
  <strong>简体中文</strong>
</p>

<p align="center">
  <a href="#原生规范插件放心使用">安全合规</a> ·
  <a href="#安装">安装</a> ·
  <a href="#使用方法">使用</a> ·
  <a href="#目前支持的功能与服务商">功能与服务商</a> ·
  <a href="#隐私与安全">隐私与安全</a> ·
  <a href="#常见问题">FAQ</a> ·
  <a href="#参与贡献">贡献</a>
</p>

<p align="center">
  <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/cbd78c3233375ed4df5ef4547b96543a86e3a0dc/demo.webp" width="840" alt="Antigravity Companion v1.0.0 演示动图：10 秒安装、连接 Gemini API、ChatGPT Codex、Ollama Cloud、本地 Ollama、OpenCode Go 与 OpenRouter（含 ZDR 开关）、在原生模型选择器中切换模型，以及查看实时上下文、用量额度、缓存命中率与费用统计" />
</p>

<table>
  <tbody>
    <tr valign="middle">
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/c00aa482e9cf5ab7ce9bcdf1034ecc6f3fd95637/demo-1-chatgpt.webp" width="580" alt="动态演示：通过浏览器 OAuth 登录 ChatGPT（OpenAI Codex），按 Command+R 重载 Antigravity，在原生模型选择器里直接使用 Codex 模型" />
      </td>
      <td width="34%">
        <h3>一键登录 ChatGPT</h3>
        <p>浏览器 OAuth 授权，实时额度与 Codex 模型即用。</p>
      </td>
    </tr>
  </tbody>
</table>

<table>
  <tbody>
    <tr valign="middle">
      <td width="34%">
        <h3>接入 OpenCode Go</h3>
        <p>粘贴 API Key，同步实时目录与 5h / 周 / 月额度。</p>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/c00aa482e9cf5ab7ce9bcdf1034ecc6f3fd95637/demo-2-opencode-go.webp" width="580" alt="动态演示：在 Settings 填入 OpenCode Go API Key，查看 5 小时 / 每周 / 每月额度，按 Command+R 重载 Antigravity，在原生模型选择器里解锁 OpenCode Go 模型" />
      </td>
    </tr>
  </tbody>
</table>

<table>
  <tbody>
    <tr valign="middle">
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/c00aa482e9cf5ab7ce9bcdf1034ecc6f3fd95637/demo-3-ollama.webp" width="580" alt="动态演示：在 Settings 填入 Ollama Cloud API Key，查看余额与默认开启的 4 款模型，按 Command+R 重载 Antigravity，在原生模型选择器里直接使用全部 4 款 Ollama Cloud 模型" />
      </td>
      <td width="34%">
        <h3>接入 Ollama Cloud</h3>
        <p>粘贴 API Key，查看余额并默认解锁 4 款模型。</p>
      </td>
    </tr>
  </tbody>
</table>

<table>
  <tbody>
    <tr valign="middle">
      <td width="34%">
        <h3>用 <code>/lead-worker</code> 拆分任务</h3>
        <p>自动查额度选模型，并发拉起 UI 和后端 Worker。</p>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/c00aa482e9cf5ab7ce9bcdf1034ecc6f3fd95637/demo-4-lead-worker.webp" width="580" alt="动态演示：使用 /lead-worker 技能实时查询服务商额度，把 UI 和后端任务分给高性价比模型，并在左侧栏并发拉起两个持久化 Worker 会话" />
      </td>
    </tr>
  </tbody>
</table>

<table>
  <tbody>
    <tr valign="middle">
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/e199c82e952dc4a1a3bfa036d663d05992373d2b/demo-5-usage.webp" width="580" alt="动态演示：打开 Usage 标签页，通过高亮框依次查看 7 天 / 30 天名义费用、缓存节省，以及按服务商 / 项目 / 模型拆分" />
      </td>
      <td width="34%">
        <h3>在 Usage 查看名义费用</h3>
        <p>7 天 / 30 天名义费用、缓存节省，以及按服务商 / 项目 / 模型拆分。</p>
      </td>
    </tr>
  </tbody>
</table>

<table>
  <tbody>
    <tr valign="middle">
      <td width="34%">
        <h3>查看 Token 用量与缓存命中</h3>
        <p>7 天 / 30 天 Token 总量、缓存命中率与分模型统计。</p>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/e199c82e952dc4a1a3bfa036d663d05992373d2b/demo-6-tokens.webp" width="580" alt="动态演示：在 Usage 标签页切换到 Token 用量视图，通过高亮框查看 7 天 / 30 天 Token 总量、89% 缓存命中率与分模型统计" />
      </td>
    </tr>
  </tbody>
</table>

---

## 原生规范插件，放心使用

- **通过严格插件校验** — 通过 `agy plugin validate --strict` 校验，遵循 Antigravity 原生插件规范接入。
- **只把外部订阅「接进来」，绝不把 Antigravity「导出去」** — 把你自己的 ChatGPT、Ollama、OpenRouter、OpenCode Go 和 Gemini API 接入 Antigravity 原生模型选择器；**绝不**把 Google Antigravity 后端暴露、转发或当成外部模型提供给第三方工具。
- **远离 ToS 封号风险** — 内置模型始终只在 Antigravity 内正常使用，不做逆向代理或后端抽离，避免触发 Google Antigravity 使用条款（ToS）封号。

---

## 安装

```bash
# 一键安装（需要 Node >= 18）
npx -y agy-companion@latest install

# 或通过 npm 全局安装
npm i -g agy-companion && agy-companion install

# 或通过 uv 安装
uvx --refresh agy-companion install
```

> **发布渠道：** 每个 `v*.*.*` tag 都会自动构建 macOS（`arm64`/`x64`）、Linux（`x64`/`arm64`）和 Windows（`x64`）的预编译二进制，发布到 [GitHub Releases](https://github.com/Jacksunwei/agy-companion/releases)、[npm](https://www.npmjs.com/package/agy-companion) 和 [PyPI](https://pypi.org/project/agy-companion/)（详见 [`docs/design/release-pipeline.md`](https://github.com/Jacksunwei/agy-companion/blob/main/docs/design/release-pipeline.md)）。如果想自己从源码编译，参考 [Build from Source](https://github.com/Jacksunwei/agy-companion/blob/main/CONTRIBUTING.md#build-from-source)。

<details>
<summary>升级、卸载、彻底清理与排查</summary>

- **升级：** Antigravity Companion 运行期间每小时自动检查一次更新（笔记本休眠唤醒后也会触发），有新版本时面板顶部会提示 **Update Available**，`npx`/`uvx` 安装可直接一键升级。点击 **Check for updates**（或版本号标签）可随时手动检查；在 **Settings → Advanced → Auto-check for updates** 可关闭后台定时检查（保留手动检查）；设置 `AGY_COMPANION_NO_UPDATE_CHECK=1` 则完全禁用更新检查。也可以直接在终端重新跑 `npx -y agy-companion@latest install` 或 `uvx --refresh agy-companion install` 升级。
- **卸载（保留配置和用量记录）：**
  ```bash
  npx -y agy-companion@latest uninstall
  # 如果 agy-companion 已在 $PATH 里，也可以直接运行：
  agy-companion uninstall
  ```
- **彻底清理（连同配置、凭据、用量记录和日志一起删掉）：**
  ```bash
  npx -y agy-companion@latest uninstall --purge
  ```
- **单次启动（不写 Shell Hook）：** `agy-companion launch`
- **环境诊断：** `agy-companion doctor`

生命周期细节和常见问题排查见 [`docs/design/dock-launcher-and-install.md`](https://github.com/Jacksunwei/agy-companion/blob/main/docs/design/dock-launcher-and-install.md) 和 [`plugin/README.md`](https://github.com/Jacksunwei/agy-companion/blob/main/plugin/README.md)。

</details>

---

## 使用方法

1. **重启 Antigravity** — 彻底退出（macOS 按 `Cmd+Q`）后重新打开以加载本地插件（Windows 从开始菜单打开 **Antigravity (Companion)**）。
2. **打开面板** — 点击 **页面菜单 → Plugins → Antigravity Companion**（或在左侧栏点 **Plugins**）。
3. **连接服务商** — 一键登录 **ChatGPT**，或填入 **OpenCode Go**、**Ollama Cloud**、**OpenRouter**、**Gemini API** 的 Key（**本地 Ollama** 打开开关即可，无需 Key）；Antigravity 内置模型会自动记录在 **Monitor** 与 **Usage** 中。
4. **重载并选模型** — 按 `⌘R`（Linux/Windows 按 `Ctrl+R`）刷新模型选择器即可切换任意已启用模型，也可用 `/lead-worker` 并发拉起 Worker 会话分担编码与测试。

---

## 目前支持的功能与服务商

| 功能 / 服务商 | 接入方式 | 支持的能力与模型 |
| --- | --- | --- |
| **Antigravity 内置模型** | 自动接入（无需配置） | 全部现有 Antigravity 模型 + 实时 **Monitor** 与 **Usage** 统计 |
| **ChatGPT (OpenAI Codex)** | 一键登录 ChatGPT | `GPT-6.3 Astra`、`GPT-6.2 Sol`、`GPT-6.1 Terra`、`GPT-6 Luna`（`Low`–`XHigh`）+ 5h / 每周额度 |
| **OpenCode Go** | 填入 API Key | 实时订阅目录（DeepSeek、GLM、Kimi、Qwen、Claude Haiku 等），支持 Prompt 缓存与 5h / 周 / 月额度 |
| **Ollama Cloud** | 填入 API Key | 12 款精选模型（默认开启 4 款），支持思考强度、参考单价与套餐/充值余额 |
| **OpenRouter** | 填入 API Key | 8 款精选前沿模型 + 实时编程搜索（`Vision`、`ZDR`、`:free`），实时单价与可选 **ZDR** |
| **Gemini API** | 填入 API Key | `Gemini 4 Carbon`、`4 Neon`、`Helium`、`4 Hydrogen`、`4 Argon`、`3.8 Flash`，保持隐式缓存 |
| **本地 Ollama** | 本地服务（无需 Key） | 自动发现本地模型，支持思考开关、可选 `num_ctx` 与 `$0.00` 计费 |
| **`/lead-worker` 与 `provider_status` MCP** | 内置技能 + MCP | 派活前查实时额度与余额，并发拉起低成本 Worker 会话 |

<details>
<summary>模型目录与协议细节</summary>

Ollama Cloud 精选目录包含 **DeepSeek V4 Pro**、**DeepSeek V4.1 Flash**、**Gemma 4 31B**、**GLM-5.3**、**GLM-5.3 Flash**、**GPT-OSS 120B**、**Hy4**、**Kimi K3.1 Pro**、**MiMo V2.6 Pro**、**MiniMax M3.1 Flash**、**Mistral Large 4** 和 **Muse Spark Open**，默认开启其中 4 款。在模型选择器里它们都带 `(Ollama)` 后缀，标明了发布方、上下文大小和实际支持的思考强度（如 `low`/`medium`/`high`/`max` 或开关），鼠标悬停还能看到每百万 Token 的参考单价。

OpenCode Go 的模型列表直接拉取自 OpenCode 公开目录，每隔几小时自动刷新，新增模型不用等插件发版就能看到。它们在选择器里带 `(OpenCode Go)` 后缀；默认开启 **Kimi K3.1 Pro** 和 **DeepSeek V4.1 Flash**，其余模型可以在 **Settings** 里按需开启。OpenCode Go 模型同时支持 OpenAI Chat Completions、OpenAI Responses 和 Anthropic Messages API——包括仅通过 Messages API 提供的 **Claude Haiku 5.5**、**Qwen4 Max** 和 **MiniMax-M3** 等模型——支持的模型会启用 Prompt 缓存，缓存写入 Token 也会在 Monitor 和 Usage & Costs 里单独统计，使缓存轮次的费用按实际价格计算，而不会混入普通输入单价。

本地 Ollama 模型通过本机 Ollama 服务（`http://127.0.0.1:11434`，无需 API Key）或远程 `https://` Ollama 主机实时发现，在模型选择器中带 `(Ollama Local)` 后缀出现，支持思考控制、结构化 JSON 输出与可选的 `num_ctx` 上下文覆盖，并在 Monitor 和 Usage & Costs 中以 `$0.00` 独立记录用量，可与 Ollama Cloud 同时共存。

</details>

---

## 隐私与安全

- **纯本地运行** — 插件仅监听 `127.0.0.1`，无任何云端中转，请求直连你配置的服务商。
- **独立权限凭据** — API Key 和令牌保存在主配置之外的仅当前用户可读写（`0600`）本地文件中。
- **绝不留存对话内容** — 本地用量日志只记录 Token 数、模型归属和延迟，绝不记录 Prompt 或回复文本。详见 [`SECURITY.md`](https://github.com/Jacksunwei/agy-companion/blob/main/SECURITY.md)。

<details>
<summary>本地 Ollama 隐私边界说明</summary>

使用 `(Ollama Local)` 模型时，所有 Prompt、工具调用与回复均只在 `127.0.0.1` 本机回环内流转（`Antigravity → agy-companion → Local Ollama`），Companion 绝不留存内容。在 Antigravity 桌面端中，插件仅合并模型目录元数据（`/v1internal:fetchAvailableModels`）并透传宿主其他调用；Antigravity 自身仍可能发起直连请求（认证、遥测等）。如需严格断网隔离，建议使用 `agy` CLI（`agy-companion models --json` 配合 `GOOGLE_GEMINI_BASE_URL`）加系统级网络隔离。

</details>

---

## 常见问题

### 会替换掉我原有的 Google Antigravity 内置模型套餐吗？

不会。内置 Antigravity 模型完全不受影响，每一轮对话你都可以自由选择内置模型或自己接入的外部订阅。

### 还没绑外部账号前，内置模型也能看实时监控和历史用量吗？

可以。装完即用：**Monitor** 会自动记录内置模型的实时上下文占用、Prompt 缓存命中与子 Agent 树；**Usage** 会在本地 SQLite 中按 `Today`、`7 days`、`30 days` 汇总缓存节省与按模型/项目拆分。

### 刚启用或接入的新模型为什么没立刻出现在模型选择器里？

按 `⌘R`（Linux/Windows 按 `Ctrl+R`）重载一次 Antigravity，刷新模型选择器的本地缓存列表即可看到。

---

## 参与贡献

欢迎各种 PR——尤其是新服务商适配（通用 OpenAI 兼容接口、Microsoft Copilot）、交互体验优化以及多平台兼容改进。OpenRouter（基于可复用的 `ChatCompletionAdapter`）和 Ollama Cloud / Local 是很好的参考模板。开发环境搭建、架构说明和贡献规范见 [`CONTRIBUTING.md`](https://github.com/Jacksunwei/agy-companion/blob/main/CONTRIBUTING.md)，也可以直接开一个 [Provider Adapter 提案](https://github.com/Jacksunwei/agy-companion/issues/new?template=provider_adapter.yml)。

---

## 觉得 Antigravity Companion 有帮助？

[**★ 点个 Star**](https://github.com/Jacksunwei/agy-companion) 关注后续更新与发版。

---

## 开源协议

基于 [Apache License 2.0](https://github.com/Jacksunwei/agy-companion/blob/main/LICENSE) 开源。
