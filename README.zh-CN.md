<p align="center">
  <img src="https://raw.githubusercontent.com/Jacksunwei/agy-companion/main/plugin/assets/logo.svg" width="88" height="88" alt="Antigravity Companion logo" />
</p>

<h1 align="center">❤️ Antigravity Companion ❤️</h1>

<p align="center">
  <strong>一个轻量、极速的本地 Rust 代理，让你已有的 AI 订阅无缝接入 Antigravity。</strong><br />
  在 Antigravity 原生模型选择器中直接使用你的 <strong>ChatGPT</strong>（OpenAI Codex）订阅、<strong>Ollama Cloud</strong> 账号、<strong>OpenRouter</strong> 密钥、<strong>OpenCode Go</strong> 订阅和 <strong>Gemini API</strong> 密钥——与内置模型并排呈现，并实时追踪上下文占用、Prompt 缓存命中与费用。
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
  <a href="#为什么选择-antigravity-companion">特性</a> ·
  <a href="#目前支持的提供商">提供商</a> ·
  <a href="#安装">安装</a> ·
  <a href="#使用方法">使用</a> ·
  <a href="#隐私与安全">安全</a> ·
  <a href="#参与贡献">贡献</a>
</p>

<p align="center">
  <img src="https://raw.githubusercontent.com/Jacksunwei/agy-companion/main/docs/assets/demo.webp" width="840" alt="Antigravity Companion 动图演示：10 秒安装、在侧边面板连接 Gemini API、ChatGPT Codex、Ollama Cloud、OpenCode Go 与 OpenRouter（含 ZDR 开关）、在原生模型选择器中一键切换，以及实时上下文、缓存命中率与费用统计" />
</p>

<table>
  <thead>
    <tr valign="top">
      <td align="center" width="25%">
        <strong>模型选择器</strong><br />
        <sub>内置模型、AI Studio、Codex、Ollama 与 OpenRouter</sub>
      </td>
      <td align="center" width="25%">
        <strong>设置（Settings）</strong><br />
        <sub>连接 ChatGPT、Ollama、OpenRouter、OpenCode Go 与 Gemini</sub>
      </td>
      <td align="center" width="25%">
        <strong>监控（Monitor）</strong><br />
        <sub>实时上下文、缓存命中与费用</sub>
      </td>
      <td align="center" width="25%">
        <strong>用量（Usage）</strong><br />
        <sub>多日开销与缓存节省统计</sub>
      </td>
    </tr>
  </thead>
  <tbody>
    <tr valign="top">
      <td align="center" width="25%">
        <img src="https://raw.githubusercontent.com/Jacksunwei/agy-companion/main/docs/assets/model-picker.png" alt="Antigravity 原生模型选择器，将内置 Gemini 和 Claude 模型与 AI Studio、OpenAI Codex、Ollama Cloud 模型并排展示" />
      </td>
      <td align="center" width="25%">
        <img src="https://raw.githubusercontent.com/Jacksunwei/agy-companion/main/docs/assets/settings.png" alt="Settings 标签页 — 连接 ChatGPT、Ollama Cloud、OpenRouter 和 Gemini API，查看剩余额度与花费上限并勾选启用模型" />
      </td>
      <td align="center" width="25%">
        <img src="https://raw.githubusercontent.com/Jacksunwei/agy-companion/main/docs/assets/monitor.png" alt="Monitor 标签页 — 实时上下文填充率、Prompt 缓存命中率、调用健康度与按模型统计" />
      </td>
      <td align="center" width="25%">
        <img src="https://raw.githubusercontent.com/Jacksunwei/agy-companion/main/docs/assets/usage.png" alt="Usage 标签页 — 7 天 Token 与费用图表，支持按模型和提供商拆分" />
      </td>
    </tr>
  </tbody>
</table>

---

## 为什么选择 Antigravity Companion？

- **一个模型选择器，整合所有订阅** —— 你的 **ChatGPT** 订阅、**Ollama Cloud** 账号、**OpenRouter** 密钥、**OpenCode Go** 订阅和 **Gemini API** 密钥会直接出现在 Antigravity 的原生模型选择器中，与内置模型并排。项目开发过程中随时切换，无需离开编辑器。*（Microsoft Copilot、本地 Ollama 以及其他 OpenAI 兼容接口即将推出。）*
- **天生轻量且极速** —— 单个静态编译的 Rust 可执行文件，整个侧边栏 UI 也已内嵌进二进制中。运行时无需安装 Node、Python 或 Electron；随 Antigravity 自动启动，仅监听本机回环地址。
- **关键路径逐字节透传** —— Gemini API 请求原样转发不做改写，隐式 Prompt 缓存和缓存折扣照常生效。代理接入的其他模型在单跳内完成协议转换，并精确统计输入、缓存与输出 Token。
- **实时上下文、缓存与开销可视化** —— 原生 **Monitor | Usage | Settings** 面板直观展示上下文窗口占用率、Prompt 缓存节省、各模型明细以及按日/按月费用。即使暂未绑定任何外部账号，也会自动记录内置 Antigravity 模型的流量。
- **无中间云服务** —— 请求从你的本机直连所配置的模型提供商，代理严格只绑定 `127.0.0.1`。所有凭据均保存在仅限当前用户可读写的本地文件中。

---

## 工作原理

Antigravity 原生使用 Gemini API 协议。Antigravity Companion 在本机启动一个轻量代理并让 Antigravity 指向它：Gemini API 流量逐字节透传，OpenAI Codex、Ollama Cloud、OpenRouter 与 OpenCode Go 对话则在单跳内实时转换。同一条数据流同时驱动侧边栏面板，使模型列表、Token 用量、Prompt 缓存命中和费用始终保持同步。单个 Rust 进程、一个本机回环端口，中间没有任何云端中转。

---

## 目前支持的提供商

| 提供商 | 连接方式 | 解锁的模型 | 状态 |
| --- | --- | --- | --- |
| **Antigravity 内置模型** | 自动接入（零配置） | 所有现有内置模型 + 实时 **Monitor** 与 **Usage** 统计 | **已就绪** |
| **ChatGPT (OpenAI Codex)** | 一键登录 ChatGPT | `GPT-6.3 Astra`、`GPT-6.2 Sol`、`GPT-6.1 Terra`、`GPT-6 Luna`（支持 `Low`–`XHigh` 推理强度） | **已就绪** |
| **Ollama Cloud** | 粘贴 Ollama API 密钥 | 12 款精选模型，附带上下文窗口与官方单价；多数支持思考强度调节 | **已就绪** |
| **OpenRouter** | 粘贴 OpenRouter API 密钥 | 8 款精选前沿模型 + 实时编程模型搜索（`Vision`、`ZDR`、`:free`），附带实时单价与可选**零数据留存（ZDR）**强制路由 | **已就绪** |
| **OpenCode Go** | 粘贴 OpenCode Go API 密钥 | 订阅包含的全部对话模型（实时目录：DeepSeek、GLM、Kimi、Qwen、Grok 等）、思考强度调节及 5 小时 / 每周 / 每月额度统计 | **已就绪** |
| **Gemini API** | 粘贴 API 密钥 | `Gemini 4 Carbon`、`Gemini 4 Neon`、`Gemini 4 Hydrogen`、`Gemini 4 Argon`、`Gemini 3.8 Flash` | **已就绪** |
| **Microsoft Copilot** | 订阅登录 | 直接在 Antigravity 内使用 Copilot 模型 | **即将推出** — 欢迎贡献 |
| **OpenAI 兼容接口** | Base URL + API 密钥 | vLLM、LM Studio、OpenAI API 等 | **即将推出** — 欢迎贡献 |
| **本地 Ollama** | 本地服务（`localhost:11434`） | 本机 Ollama 运行的各类模型 | **即将推出** — 欢迎贡献 |

Ollama Cloud 精选模型目录包含 **DeepSeek V4 Pro**、**DeepSeek V4.1 Flash**、**Gemma 4 31B**、**GLM-5.3**、**GLM-5.3 Flash**、**GPT-OSS 120B**、**Hunyuan 4**、**Kimi K3.1 Pro**、**MiMo V2.6 Pro**、**MiniMax M3.1 Flash**、**Mistral Large 4** 和 **Muse Spark Open**，默认启用其中 4 款。在模型选择器中它们会带有 `(Ollama)` 后缀，每个条目都标注了发布方、上下文窗口大小、实际支持的思考强度选项（如 `low`/`medium`/`high`/`max` 或思考开关），并在悬浮提示中展示每百万 Token 的参考单价，方便选择前预估成本。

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

> **发布渠道：** 每个 `v*.*.*` 标签都会为 macOS（`arm64`/`x64`）、Linux（`x64`/`arm64`）和 Windows（`x64`）发布预编译二进制，分发渠道包括 [GitHub Releases](https://github.com/Jacksunwei/agy-companion/releases)、[npm](https://www.npmjs.com/package/agy-companion) 与 [PyPI](https://pypi.org/project/agy-companion/)（详见 [`docs/design/release-pipeline.md`](https://github.com/Jacksunwei/agy-companion/blob/main/docs/design/release-pipeline.md)）。如需从本地源码构建运行，请参阅 [Build from Source](https://github.com/Jacksunwei/agy-companion/blob/main/CONTRIBUTING.md#build-from-source)。

<details>
<summary>升级、卸载、彻底清理与故障排查</summary>

- **升级：** Antigravity Companion 运行期间每小时自动检查一次更新（包含笔记本休眠唤醒后），并在面板顶部显示 **Update Available**，对于 `npx`/`uvx` 安装支持一键升级。你可以随时点击 **Check for updates**（或版本号胶囊）手动检查，在 **Settings → Advanced → Auto-check for updates** 中关闭后台自动检查（仍保留手动检查），或设置环境变量 `AGY_COMPANION_NO_UPDATE_CHECK=1` 禁用所有更新检查。也可在终端执行 `npx -y agy-companion@latest install` 或 `uvx --refresh agy-companion install` 升级。
- **卸载（保留你的配置与用量历史）：**
  ```bash
  npx -y agy-companion@latest uninstall
  # 如果 agy-companion 已在 $PATH 中，也可以直接运行：
  agy-companion uninstall
  ```
- **彻底清理（同时删除配置、凭据、用量历史与日志）：**
  ```bash
  npx -y agy-companion@latest uninstall --purge
  ```
- **单次启动（不安装 Shell Hook）：** `agy-companion launch`
- **环境诊断：** `agy-companion doctor`

生命周期细节与故障排查请参考 [`docs/design/dock-launcher-and-install.md`](https://github.com/Jacksunwei/agy-companion/blob/main/docs/design/dock-launcher-and-install.md) 和 [`plugin/README.md`](https://github.com/Jacksunwei/agy-companion/blob/main/plugin/README.md)。

</details>

---

## 使用方法

1. **打开 Antigravity** —— 从 Dock、Spotlight 或启动器打开*（如果已在运行，请先彻底退出——macOS 上按 `Cmd+Q`——再重新打开；Windows 请从开始菜单启动 **Antigravity (Companion)**）*。
2. **打开侧边面板** —— 点击**页面按钮（page button）**打开页面菜单，依次选择 **Plugins → Antigravity Companion**（或在左侧边栏打开 **Plugins** 查看全页视图）。你也可以直接对 Antigravity 说：*“Open the Antigravity Companion settings panel”*。

   <p align="center">
     <img src="https://raw.githubusercontent.com/Jacksunwei/agy-companion/main/docs/assets/open-panel.png" width="420" alt="Antigravity 页面菜单 → Plugins → Antigravity Companion" />
     <br />
     <sub><strong>通过页面菜单 → Plugins → Antigravity Companion 打开面板</strong></sub>
   </p>

3. **连接你的订阅**（即使不连接，也可以立即在 **Monitor** 和 **Usage** 中查看内置模型的实时统计）：
   - **ChatGPT (OpenAI Codex)：** 点击 **Sign in with ChatGPT** 并勾选希望出现在模型选择器中的 `GPT-6.x` 模型。当 Codex 返回额度信息时，**Settings → OpenAI Codex** 会显示你的 5 小时与每周剩余额度及重置时间。
   - **Ollama Cloud：** 粘贴你的 [Ollama API 密钥](https://ollama.com/settings/keys)，点击 **Save**，再点击 **Test** 验证连通性，然后勾选需要的精选模型。同一卡片会显示套餐内剩余额度与重置时间；若账号有单独购买的额度余额，也会一并展示。
   - **OpenRouter：** 粘贴你的 [OpenRouter API 密钥](https://openrouter.ai/settings/keys)，点击 **Save** 与 **Test**。你可以直接勾选精选前沿模型，或在实时目录中按 `Coding-ready`、`Vision`、`ZDR`、`:free` 筛选并查看每百万 Token 实时单价，还可开启 **Zero Data Retention (ZDR)** 强制仅走零数据留存节点。
   - **Gemini API：** 粘贴你的 [Gemini API 密钥](https://aistudio.google.com/api-keys) 并点击 **Save**，启用的 Gemini 模型会立即与 Antigravity 内置模型并排显示。
4. **选择模型开始使用** —— 打开模型选择器挑选任意已启用的代理模型，或在同一段对话中随时切回 Antigravity 内置模型。

---

## 隐私与安全

Antigravity Companion 严格在本地运行：代理仅绑定 `127.0.0.1`，并在提供服务前再次校验实际监听地址。各提供商的 API 密钥独立存放在主配置之外、仅当前用户可读写的权限文件中；本地用量统计仅记录 Token 数、模型与提供商归属、延迟及请求关联 ID，**绝不记录任何 Prompt 或回复正文**；你与模型提供商之间不存在任何中转云服务。漏洞上报与详细安全说明请参阅 [`SECURITY.md`](https://github.com/Jacksunwei/agy-companion/blob/main/SECURITY.md)。

---

## 参与贡献

欢迎各种形式的贡献——尤其是新的提供商适配器（通用 OpenAI 兼容接口、本地 Ollama、Microsoft Copilot）、交互体验优化以及跨平台打磨。OpenRouter（基于可复用的 `ChatCompletionAdapter`）与 Ollama Cloud 均已作为一等提供商落地，是新增提供商的良好参考。开发配置、架构说明与规范请参阅 [`CONTRIBUTING.md`](https://github.com/Jacksunwei/agy-companion/blob/main/CONTRIBUTING.md)，也可以直接提交一个 [Provider Adapter 提案](https://github.com/Jacksunwei/agy-companion/issues/new?template=provider_adapter.yml)。

---

## 许可证

本项目基于 [Apache License 2.0](https://github.com/Jacksunwei/agy-companion/blob/main/LICENSE) 开源。
