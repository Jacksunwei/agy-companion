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
  <a href="https://github.com/Jacksunwei/agy-companion/stargazers"><img src="https://img.shields.io/github/stars/Jacksunwei/agy-companion.svg" alt="GitHub stars" /></a>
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
  <a href="#为什么用-antigravity-companion">特性</a> ·
  <a href="#目前支持的服务商">服务商</a> ·
  <a href="#安装">安装</a> ·
  <a href="#使用方法">使用</a> ·
  <a href="#隐私与安全">安全</a> ·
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
        <h3>一键登录 ChatGPT（OpenAI Codex）</h3>
        <p>浏览器一键 OAuth 登录，实时查看 5 小时 / 每周额度，按 <code>⌘R</code> 重载后即可在原生模型选择器里直接使用 <code>GPT-6.3 Astra</code>、<code>GPT-6.2 Sol</code>。</p>
      </td>
    </tr>
  </tbody>
</table>

<table>
  <tbody>
    <tr valign="middle">
      <td width="34%">
        <h3>接入 OpenCode Go</h3>
        <p>粘贴 OpenCode Go API Key 自动拉取实时目录（<code>DeepSeek V4.1 Flash</code>、<code>Kimi K3.1 Pro</code> 等），同步展示 5 小时 / 每周 / 每月额度，<code>⌘R</code> 重载即用。</p>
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
        <p>粘贴 Ollama API Key 查看套餐余额与充值余额，默认开启 4 款精选模型（<code>DeepSeek V4.1 Flash</code>、<code>Gemma 4 31B</code>、<code>GLM-5.3</code>、<code>Kimi K3.1 Pro</code>），<code>⌘R</code> 重载后同步到选择器。</p>
      </td>
    </tr>
  </tbody>
</table>

<table>
  <tbody>
    <tr valign="middle">
      <td width="34%">
        <h3>用 <code>/lead-worker</code> 拆分多会话</h3>
        <p>一条 <code>/lead-worker</code> 指令自动通过 <code>provider_status</code> 查额度、按成本分配模型，并在左侧栏并发拉起 UI 和后端两个持久化 Worker 会话，省下主模型额度。</p>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/c00aa482e9cf5ab7ce9bcdf1034ecc6f3fd95637/demo-4-lead-worker.webp" width="580" alt="动态演示：使用 /lead-worker 技能实时查询服务商额度，把 UI 和后端任务分给高性价比模型，并在左侧栏并发拉起两个持久化 Worker 会话" />
      </td>
    </tr>
  </tbody>
</table>

---

## 为什么用 Antigravity Companion

- **一个模型列表用所有订阅** — 你的 **ChatGPT** 订阅、**Ollama Cloud** 账号、**本地 Ollama** 模型、**OpenRouter** Key、**OpenCode Go** 订阅和 **Gemini API** Key 都会直接出现在 Antigravity 原生模型选择器里，和内置模型放在一起。开发途中随时切模型，不用切出编辑器。*（Microsoft Copilot 以及其他 OpenAI 兼容接口正在计划中。）*
- **单文件、零运行时依赖** — 编译成一个静态 Rust 可执行文件，整个侧边栏 UI 也打包在二进制里。运行时不需要装 Node、Python 或 Electron，随 Antigravity 自动启动，只监听本机回环地址。
- **不破坏 Gemini 隐式缓存，第三方模型一跳直连** — 发往 Gemini API 的请求会做确定性规范化并隔离思考签名（无签名分片走零拷贝流式直通），保证跨轮次隐式 Prompt 缓存和缓存折扣稳定生效。接入的其他第三方模型在一跳内完成协议转换，并统计输入、缓存和输出 Token。
- **实时看上下文、缓存和费用** — 原生 **Monitor | Usage | Settings** 面板会实时显示上下文窗口占用、Prompt 缓存省下的费用、各模型明细以及按日/按月开销。就算暂时不绑任何外部账号，也会记录内置 Antigravity 模型的用量。
- **纯本地运行，无云端中转** — 请求从本机直连你配置的服务商，插件本地服务只绑定 `127.0.0.1`。所有凭据都保存在仅当前用户可读写的本地文件里。
- **用 `/lead-worker` + 只读 MCP 省下主模型额度** — 内置 [`lead-worker`](https://github.com/Jacksunwei/agy-companion/blob/main/plugin/skills/lead-worker/SKILL.md)（配套 [`worker`](https://github.com/Jacksunwei/agy-companion/blob/main/plugin/skills/worker/SKILL.md) 技能）和只读 MCP 服务（`agy-companion_mcp`，提供 `provider_status` 工具）。Lead 会话在派活前先查各服务商的可用性、额度窗口、余额、重置时间和冷却状态，再把编码、跑测试这类重复活交给低成本 Worker。

---

## 工作原理

Antigravity 默认走 Gemini API 协议。Antigravity Companion 作为本地插件进程（sidecar）运行在本机回环端口上：Gemini API 流量经确定性规范化并隔离思考签名后转发（无签名分片走零拷贝流式直通，不破坏隐式 Prompt 缓存），而 OpenAI Codex、Ollama Cloud、本地 Ollama、OpenRouter 和 OpenCode Go 的对话在一跳内完成协议转换。同一条数据流同时驱动侧边栏面板，保证模型列表、Token 用量、Prompt 缓存命中率和费用始终同步。整个过程只有一个 Rust 进程、一个本机回环端口，没有中间云服务。

---

## 目前支持的服务商

| 服务商 | 接入方式 | 支持的模型 | 状态 |
| --- | --- | --- | --- |
| **Antigravity 内置模型** | 自动接入（无需配置） | 全部现有 Antigravity 模型 + 实时 **Monitor** 与 **Usage** 统计 | **可用** |
| **ChatGPT (OpenAI Codex)** | 一键登录 ChatGPT | `GPT-6.3 Astra`、`GPT-6.2 Sol`、`GPT-6.1 Terra`、`GPT-6 Luna`（支持 `Low`–`XHigh` 推理强度） | **可用** |
| **Ollama Cloud** | 填入 Ollama API Key | 12 款精选模型，带上下文长度与官方参考单价；多数支持调节思考强度 | **可用** |
| **OpenRouter** | 填入 OpenRouter API Key | 8 款精选前沿模型 + 实时编程模型搜索（`Vision`、`ZDR`、`:free`），带实时单价与可选**零数据留存（ZDR）**限制 | **可用** |
| **OpenCode Go** | 填入 OpenCode Go API Key | 订阅包含的全部对话模型（实时目录：DeepSeek、GLM、Kimi、Qwen、Grok 等），通过 Chat Completions、Responses 与 Anthropic Messages 三种 API 服务（含 Prompt 缓存与缓存写入统计）、思考强度调节及 5 小时 / 每周 / 每月额度统计 | **可用** |
| **Gemini API** | 填入 API Key | `Gemini 4 Carbon`、`Gemini 4 Neon`、`Gemini Helium`、`Gemini 4 Hydrogen`、`Gemini 4 Argon`、`Gemini 3.8 Flash` | **可用** |
| **本地 Ollama** | 本地服务（`http://127.0.0.1:11434`，无需 API Key） | 本机 Ollama 已拉取的任意对话模型（实时发现、思考开关、可选 `num_ctx`、`$0.00` 计费） | **可用** |
| **Microsoft Copilot** | 订阅登录 | 直接在 Antigravity 里用 Copilot 模型 | **计划中** — 欢迎 PR |
| **OpenAI 兼容接口** | Base URL + API Key | vLLM、LM Studio、OpenAI API 等 | **计划中** — 欢迎 PR |

Ollama Cloud 精选目录包含 **DeepSeek V4 Pro**、**DeepSeek V4.1 Flash**、**Gemma 4 31B**、**GLM-5.3**、**GLM-5.3 Flash**、**GPT-OSS 120B**、**Hy4**、**Kimi K3.1 Pro**、**MiMo V2.6 Pro**、**MiniMax M3.1 Flash**、**Mistral Large 4** 和 **Muse Spark Open**，默认开启其中 4 款。在模型选择器里它们都带 `(Ollama)` 后缀，标明了发布方、上下文大小和实际支持的思考强度（如 `low`/`medium`/`high`/`max` 或开关），鼠标悬停还能看到每百万 Token 的参考单价。

OpenCode Go 的模型列表直接拉取自 OpenCode 公开目录，每隔几小时自动刷新，新增模型不用等插件发版就能看到。它们在选择器里带 `(OpenCode Go)` 后缀；默认开启 **Kimi K3.1 Pro** 和 **DeepSeek V4.1 Flash**，其余模型可以在 **Settings** 里按需开启。OpenCode Go 模型同时支持 OpenAI Chat Completions、OpenAI Responses 和 Anthropic Messages API——包括仅通过 Messages API 提供的 **Claude Haiku 5.5**、**Qwen4 Max** 和 **MiniMax-M3** 等模型——支持的模型会启用 Prompt 缓存，缓存写入 Token 也会在 Monitor 和 Usage & Costs 里单独统计，使缓存轮次的费用按实际价格计算，而不会混入普通输入单价。

本地 Ollama 模型通过本机 Ollama 服务（`http://127.0.0.1:11434`，无需 API Key）或远程 `https://` Ollama 主机实时发现，在模型选择器中带 `(Ollama Local)` 后缀出现，支持思考控制、结构化 JSON 输出与可选的 `num_ctx` 上下文覆盖，并在 Monitor 和 Usage & Costs 中以 `$0.00` 独立记录用量，可与 Ollama Cloud 同时共存。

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

1. **打开 Antigravity** — 从 Dock、Spotlight 或应用启动器打开*（如果本来就在运行，请先彻底退出——macOS 按 `Cmd+Q`——再重开；Windows 请从开始菜单打开 **Antigravity (Companion)**）*。
2. **打开插件面板** — 点击**页面按钮**打开页面菜单，选 **Plugins → Antigravity Companion**（或者在左侧边栏点 **Plugins** 打开全屏视图）。也可以直接在对话框里让 Antigravity 帮你打开：*"Open the Antigravity Companion settings panel"*。

   <p align="center">
     <img src="https://raw.githubusercontent.com/Jacksunwei/agy-companion/main/docs/assets/open-panel.png" width="420" alt="Antigravity 页面菜单 → Plugins → Antigravity Companion" />
     <br />
     <sub><strong>通过页面菜单 → Plugins → Antigravity Companion 打开面板</strong></sub>
   </p>

3. **连接你的账号或 Key**（暂时不连也可以直接在 **Monitor** 和 **Usage** 里看内置模型的实时统计）：
   - **ChatGPT (OpenAI Codex)：** 点击 **Sign in with ChatGPT** 完成登录，然后勾选要在选择器里显示的 `GPT-6.x` 模型。Codex 返回额度数据时，**Settings → OpenAI Codex** 会显示 5 小时和每周剩余额度及重置时间。
   - **Ollama Cloud：** 填入你的 [Ollama API Key](https://ollama.com/settings/keys)，点 **Save** 再点 **Test** 验证连通性，按需勾选精选模型。卡片里会同时显示套餐内剩余额度和重置时间，以及额外购买的余额（如有）。
   - **OpenRouter：** 填入你的 [OpenRouter API Key](https://openrouter.ai/keys)，点 **Save** 和 **Test**。可以直接勾选精选模型，或在实时目录里按 `Coding-ready`、`Vision`、`ZDR`、`:free` 过滤并查看每百万 Token 单价，也可以开启 **Zero Data Retention (ZDR)** 强制只走零数据留存节点。
   - **OpenCode Go：** 填入你的 [OpenCode Go API Key](https://opencode.ai/console/go)，点 **Save** 再点 **Test**。可在实时目录中勾选任意模型（默认开启 `Kimi K3.1 Pro` 和 `DeepSeek V4.1 Flash`），并在卡片内查看 5 小时、每周和每月的额度使用情况。
   - **Gemini API：** 填入你的 [Gemini API Key](https://aistudio.google.com/api-keys) 并点 **Save**，启用的 Gemini 模型就会出现在 Antigravity 内置模型旁边。
   - **本地 Ollama（Ollama Local）：** 启动本地 Ollama（`ollama serve`），在 **Settings → Ollama Local** 打开开关（无需 API Key，默认连接 `http://127.0.0.1:11434`，也支持远程 `https://` 服务），可按需设置上下文覆盖值（`num_ctx`），并勾选自动发现的本地模型，它们会带 `(Ollama Local)` 后缀出现在选择器中。
4. **选模型开干** — 打开模型选择器挑任意已启用的插件模型，也可以在同一个对话里随时切回 Antigravity 内置模型。遇到多步骤大任务时，跑 `/lead-worker` 让高阶模型当 Lead，把写代码、跑测试交给更快的 Worker，自己只管验收把关。

---

## 隐私与安全

Antigravity Companion 完全在本地运行：插件本地服务只绑定 `127.0.0.1`，并在启动监听后再次校验绑定地址。各服务商的 API Key 单独保存在主配置之外、仅当前用户可读写的权限文件中；本地用量统计只记录 Token 数、模型与服务商归属、延迟及请求关联 ID，**绝不记录任何 Prompt 或回复内容**；你与模型服务商之间没有任何云端中转。漏洞上报与安全设计细节见 [`SECURITY.md`](https://github.com/Jacksunwei/agy-companion/blob/main/SECURITY.md)。

> **本地 Ollama 隐私边界说明：** 使用 `(Ollama Local)` 模型时，所有 Prompt、代码片段、工具调用与回复均仅在 `127.0.0.1` 本机回环内流转（`Antigravity → agy-companion → Local Ollama`），Companion 遵循宪章 `C1` 绝不留存内容。在 Antigravity 桌面端中，插件通过合并 Google 的模型目录响应（`/v1internal:fetchAvailableModels`，仅元数据）注入本地模型条目，并透传宿主发起的其他 `/v1internal` 请求；Antigravity 自身也可能产生不经过代理的直连网络请求（如登录认证、遥测或内置辅助调用）。如需严格断网隔离，建议使用 `agy` CLI（`agy-companion models --json` 配合 `GOOGLE_GEMINI_BASE_URL`）并结合操作系统级网络隔离。

---

## 常见问题

### 如何把自己的模型或第三方 AI 订阅接入 Google Antigravity？

Antigravity Companion 将外部**第三方 AI 订阅与 API Key** 直接接入 Google Antigravity 原生模型选择器，放在内置模型旁边。它独立于 Google 官方的 Google AI Pro / Ultra 套餐，也不会替代原有套餐——你可以在每次对话中自由切换内置模型或第三方服务商。通过 `npx -y agy-companion@latest install`（或 `uvx --refresh agy-companion install`）约 10 秒即可完成安装，随后重启 Antigravity 即可。

### 可以把 ChatGPT Plus 或 Pro（OpenAI Codex）订阅接入 Google Antigravity 吗？

可以。打开 **Plugins → Antigravity Companion → Settings**，点击 **Sign in with ChatGPT** 通过本地 `127.0.0.1` OAuth PKCE 流程完成登录，即可启用 `GPT-6.x` 系列 Codex 模型（`GPT-6.3 Astra`、`GPT-6.2 Sol`、`GPT-6.1 Terra`、`GPT-6 Luna`），支持 `Low`–`XHigh` 推理强度调节；当 Codex 返回额度数据时，卡片还会展示 5 小时和每周剩余额度及重置时间。

### 如何在 Google Antigravity 中使用 OpenRouter（含零数据留存 ZDR）？

前往 [`openrouter.ai/keys`](https://openrouter.ai/keys) 创建 API Key，粘贴到 **Settings → OpenRouter** 后依次点击 **Save** 与 **Test**。你可以启用精选前沿模型，或在实时目录中按 `Coding-ready`、`All`、`Vision`、`ZDR`、`:free` 筛选并查看每百万 Token 实时定价与 Key 消费/额度上限。开启 **Zero Data Retention (ZDR)** 开关会严格请求 ZDR 路由（`provider: { zdr: true, data_collection: "deny" }`），若无可用 ZDR 节点则 fail-closed 返回 `404`。

### 如何连接 Ollama Cloud 或 OpenCode Go？

- **Ollama Cloud：** 从 [`ollama.com/settings/keys`](https://ollama.com/settings/keys) 获取 API Key，点击 **Save** 和 **Test**，即可启用 12 款精选 `(Ollama)` 模型（含 `DeepSeek V4.1 Flash`、`Gemma 4 31B`、`GLM-5.3`、`Kimi K3.1 Pro` 等），支持思考强度设置、单价悬停提示以及套餐内额度与额外余额显示。
- **本地 Ollama（Ollama Local）：** 本地运行 `ollama serve` 后在 **Settings → Ollama Local** 打开开关即可连接 `http://127.0.0.1:11434`（或远程 `https://` Ollama 服务），无需 API Key。插件通过 `/api/tags` 与 `/api/show` 实时发现已拉取的对话模型、自动过滤纯 Embedding 模型、支持思考控制与可选 `num_ctx` 上下文覆盖，并以 `$0.00` 独立记录用量，可与 Ollama Cloud 同时共存。
- **OpenCode Go：** 从 [`opencode.ai/console/go`](https://opencode.ai/console/go) 获取 API Key，点击 **Save** 和 **Test**，即可从每 6 小时自动刷新的实时目录中勾选模型。OpenCode Go 同时适配 OpenAI Chat Completions、OpenAI Responses 与 Anthropic Messages API，支持 Prompt 缓存、`cache_write_tokens` 计费统计以及 5 小时 / 每周 / 每月额度显示。

### Antigravity Companion 如何统计 Token 用量、Prompt 缓存命中和费用？

无需配置外部账号，安装后即可自动为 **Google Antigravity 内置模型**统计用量。**Monitor** 标签页展示当前对话的上下文窗口占用、Prompt 缓存命中率、近期调用状态点、`Main session` 预估费用以及包含子 Agent 递归树在内的 `Overall usage` 总览；**Usage** 标签页基于本地 SQLite（`usage.db`）汇总 `Today`、`7 days`、`30 days` 的开销与 Token 数、估算缓存节省金额，并支持按 `Provider` / `Project` / `Model` 维度拆分。

### Antigravity Companion 会读取或上传我的 Prompt，或者经过第三方云端中转吗？

不会。Rust 本地服务仅绑定 `127.0.0.1` 回环地址，所有请求均从本机直连你配置的服务商，没有任何云端中转服务。所有凭据存放在 Antigravity 主配置 `config.json` 之外、仅当前用户可读写的 `auth/`（`0700`/`0600`）文件中；遵循项目宪章 `C1` 规则，插件绝不记录、缓存或持久化任何 Prompt、模型回复、思考文本或工具调用内容。

---

## 参与贡献

欢迎各种 PR——尤其是新服务商适配（通用 OpenAI 兼容接口、Microsoft Copilot）、交互体验优化以及多平台兼容改进。OpenRouter（基于可复用的 `ChatCompletionAdapter`）和 Ollama Cloud / Local 是很好的参考模板。开发环境搭建、架构说明和贡献规范见 [`CONTRIBUTING.md`](https://github.com/Jacksunwei/agy-companion/blob/main/CONTRIBUTING.md)，也可以直接开一个 [Provider Adapter 提案](https://github.com/Jacksunwei/agy-companion/issues/new?template=provider_adapter.yml)。

---

<p align="center">
  <strong>觉得 Antigravity Companion 有帮助？</strong><br />
  <a href="https://github.com/Jacksunwei/agy-companion"><strong>★ 点个 Star</strong></a> 关注后续更新与发版。<br /><br />
  <a href="https://github.com/Jacksunwei/agy-companion/stargazers"><img src="https://img.shields.io/github/stars/Jacksunwei/agy-companion.svg?style=social" alt="Star Jacksunwei/agy-companion on GitHub" /></a>
</p>

---

## 开源协议

基于 [Apache License 2.0](https://github.com/Jacksunwei/agy-companion/blob/main/LICENSE) 开源。
