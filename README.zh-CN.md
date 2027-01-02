<p align="center">
  <img src="https://raw.githubusercontent.com/Jacksunwei/agy-companion/main/plugin/assets/logo.svg" width="88" height="88" alt="Antigravity Companion logo" />
</p>

<h1 align="center">Antigravity Companion</h1>

<p align="center">
  <strong>轻量、纯本地的 Rust 插件，给 Google Antigravity（<code>agy</code>）装上外挂：模型更多、额度更耐造、用量实时可见。</strong><br />
  直接在 Antigravity 原生模型选择器里接入你已有的 <strong>ChatGPT</strong>（OpenAI Codex）、<strong>Ollama Cloud</strong>、<strong>本地 Ollama</strong>、<strong>OpenRouter</strong>、<strong>OpenCode Go</strong>、<strong>Gemini API</strong> 以及<strong>自定义 OpenAI 兼容端点</strong>（内置一键 <strong>DeepSeek</strong> 预设），和内置模型混用、随时切换；用 <code>/lead-worker</code> 配合只读 MCP（<code>provider_status</code>）先查额度再派活，把写代码、跑测试分给高性价比 Worker，把主力高阶额度留给关键任务；不管接没接外部账号，上下文占用、Prompt 缓存命中、剩余额度和费用都能实时看清。
</p>

<p align="center">
  <a href="https://x.com/jacksunwei"><img src="https://img.shields.io/badge/connect-%40jacksunwei-000000?logo=x&amp;logoColor=white" alt="Connect with @jacksunwei on X" /></a>
  <a href="https://www.npmjs.com/package/agy-companion"><img src="https://img.shields.io/npm/v/agy-companion.svg" alt="npm version" /></a>
  <a href="https://pypi.org/project/agy-companion/"><img src="https://img.shields.io/pypi/v/agy-companion.svg" alt="PyPI version" /></a>
  <a href="https://github.com/Jacksunwei/agy-companion/actions/workflows/ci.yml?query=branch%3Amain+event%3Apush"><img src="https://github.com/Jacksunwei/agy-companion/actions/workflows/ci.yml/badge.svg?branch=main&amp;event=push" alt="CI status on main" /></a>
  <img src="https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey.svg" alt="Platforms: macOS, Linux, Windows" />
  <a href="https://github.com/Jacksunwei/agy-companion/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" alt="License: Apache-2.0" /></a>
</p>

<p align="center">
  <a href="https://github.com/Jacksunwei/agy-companion/blob/main/README.md">English</a> ·
  <strong>简体中文</strong>
</p>

<p align="center">
  <a href="#原生规范插件放心使用">安全说明</a> ·
  <a href="#安装">安装</a> ·
  <a href="#使用方法">使用</a> ·
  <a href="#目前支持的功能与服务商">功能与服务商</a> ·
  <a href="#隐私与安全">隐私与安全</a> ·
  <a href="#常见问题">FAQ</a> ·
  <a href="#参与贡献">贡献</a>
</p>

<p align="center">
  <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/17006e7ea7dfc7493c296f6f28f152e29b4f087f/demo-zh.webp" width="840" alt="Antigravity Companion 演示动图：10 秒装好插件，全新 Subscriptions 与 Pay-as-you-go 主从设置页首屏直看实时额度与余额，依次接入 ChatGPT Codex、OpenCode Go、Ollama Cloud 与本地 Ollama、OpenRouter（支持 ZDR）、Gemini API 及 DeepSeek / 自定义 OpenAI 兼容接口，在原生模型选择器里直接切换模型，并实时查看上下文占用、缓存命中和费用估算" />
</p>

<table>
  <tbody>
    <tr valign="middle">
      <td width="34%">
        <h3>一键登录 ChatGPT</h3>
        <ul>
          <li>浏览器一键 OAuth 授权</li>
          <li>Codex 模型进原生选择器</li>
          <li>实时额度显示</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/17006e7ea7dfc7493c296f6f28f152e29b4f087f/demo-1-chatgpt-zh.webp" width="580" alt="演示动图：在 Settings 的 Subscriptions 分组打开 OpenAI Codex，通过浏览器 OAuth 登录 ChatGPT，主页面直看实时 5h/周额度，按 Command+R 刷新后在原生模型选择器里直接选到 Codex 模型" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>接入 OpenCode Go</h3>
        <ul>
          <li>填入 API Key 即用</li>
          <li>自动同步最新模型列表</li>
          <li>5h / 周 / 月滚动额度</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/17006e7ea7dfc7493c296f6f28f152e29b4f087f/demo-2-opencode-go-zh.webp" width="580" alt="演示动图：在 Settings 的 Subscriptions 分组打开 OpenCode Go 并填入 API Key，在详情页与主页面实时查看 5 小时 / 周 / 月额度，即可在原生模型选择器里选用 OpenCode Go 模型" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>接入 Ollama Cloud</h3>
        <ul>
          <li>填入 API Key 即用</li>
          <li>4 款精选模型 + 本地开关</li>
          <li>实时套餐与充值余额</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/17006e7ea7dfc7493c296f6f28f152e29b4f087f/demo-3-ollama-zh.webp" width="580" alt="演示动图：在 Settings 的 Subscriptions 分组打开 Ollama，填入 Ollama Cloud API Key 并统一管理本地 Ollama 开关，查看套餐与充值余额以及默认开启的 4 款精选模型，刷新后即可在原生模型选择器里使用" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>接入 DeepSeek 与自定义接口</h3>
        <ul>
          <li>内置一键 DeepSeek 预设</li>
          <li>实时余额与 <code>/models</code> 自动发现</li>
          <li>支持任意 OpenAI 兼容中转或本地服务</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/17006e7ea7dfc7493c296f6f28f152e29b4f087f/demo-10-deepseek-custom-zh.webp" width="580" alt="演示动图：在 Settings 的 Pay-as-you-go 分组打开内置 DeepSeek 预设，填入 API Key，在主页面直看实时余额与已发现模型，按 Command+R 刷新后即可在原生模型选择器里选用 DeepSeek Reasoner" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>用 <code>/lead-worker</code> 拆任务</h3>
        <ul>
          <li>先查实时额度再派活</li>
          <li>按性价比分配前后端任务</li>
          <li>拉起多个并行 Worker 会话</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/2e77a4b65c99e7dadefd3aba8fbe32808296b225/demo-4-lead-worker-zh.webp" width="580" alt="演示动图：输入 /lead-worker 自动查询各服务商实时额度，把 UI 和后端任务分给高性价比模型，并在左侧栏拉起两个独立的 Worker 会话" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>在 Usage 看估算费用与省了多少</h3>
        <ul>
          <li>7 天 / 30 天官网折算费用</li>
          <li>Prompt 缓存省下的开销</li>
          <li>按服务商 / 项目 / 模型拆解</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/2e77a4b65c99e7dadefd3aba8fbe32808296b225/demo-5-usage-zh.webp" width="580" alt="演示动图：打开 Usage 标签页，高亮展示 7 天 / 30 天按官网价折算的费用、缓存省下的开销，以及按服务商 / 项目 / 模型拆解" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>看清 Token 消耗与缓存命中</h3>
        <ul>
          <li>7 天 / 30 天 Token 总量</li>
          <li>Prompt 缓存命中率</li>
          <li>各模型消耗占比</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/2e77a4b65c99e7dadefd3aba8fbe32808296b225/demo-6-tokens-zh.webp" width="580" alt="演示动图：切换到 Token 用量视图，高亮展示 7 天 / 30 天 Token 总量、89% 缓存命中率以及各模型消耗占比" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>在终端直接使用 <code>agyc</code></h3>
        <ul>
          <li>用 <code>agyc</code> 直接替代 <code>agy</code></li>
          <li>在 <code>/model</code> 选用外部模型</li>
          <li>无需修改 shell 配置</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/bdd541b8c8a2f65feb5b61cb7fca70627cb9a784/demo-7-agyc-cli.webp" width="580" alt="演示动图：在终端运行 agyc，通过 /model 选择 DeepSeek V4.1 Flash (OpenCode Go) (High)，共享本地代理直接对话且无需修改 shell 配置" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>用 <code>agyc --hub</code><br />启动浏览器 Web UI</h3>
        <ul>
          <li>在浏览器打开 Antigravity Web UI</li>
          <li>原生选择器直接用外部模型</li>
          <li>用 <code>agy-companion ui</code><br />管理服务商与模型</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/bdd541b8c8a2f65feb5b61cb7fca70627cb9a784/demo-8-agyc-hub.webp" width="580" alt="演示动图：在 agyc --hub 浏览器 Web UI 的原生模型选择器中选用 DeepSeek V4.1 Flash (OpenCode Go) High 并实时流式对话" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>在 Orca 中使用 <code>agyc</code></h3>
        <ul>
          <li>把 Antigravity Command 设为<br /><code>~/.local/bin/agyc</code></li>
          <li>直接选用在 <code>agy-companion ui</code><br />里配置的任意模型</li>
          <li>多 worktree 共享同一个本地代理</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/a756cb729d3e23f81719d1c535ebce66645d325d/demo-9-orca-agyc-zh.webp" width="580" alt="演示动图：在 Orca Settings -> Agents -> Antigravity 将 Command 设为 ~/.local/bin/agyc，开启全新会话，筛选选中 DeepSeek V4.1 Flash (OpenCode Go) 并实时流式回复" />
      </td>
    </tr>
  </tbody>
</table>

---

## 原生规范插件，放心使用

- **符合原生插件规范** — 通过 `agy plugin validate --strict` 严格校验，严格按 Antigravity 官方插件协议接入。
- **只把外部订阅「接进来」，绝不把 Antigravity「导出去」** — 只负责把你自己的 ChatGPT、Ollama、OpenRouter、OpenCode Go、Gemini API 和自定义 OpenAI 兼容端点接进 Antigravity 原生选择器，**绝不**把 Google Antigravity 后端转出去给第三方工具当 API 用。
- **单向接入设计** — 只把你自己的账号接进来，不把 Antigravity 的模型提供给其他工具。详见 [Antigravity 条款](https://antigravity.google/terms)第 6 条。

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

> **发布渠道：** 每次打 `v*.*.*` tag 都会自动构建 macOS（`arm64`/`x64`）、Linux（`x64`/`arm64`）和 Windows（`x64`）预编译包，同步发到 [GitHub Releases](https://github.com/Jacksunwei/agy-companion/releases)、[npm](https://www.npmjs.com/package/agy-companion) 和 [PyPI](https://pypi.org/project/agy-companion/)（详见 [`docs/design/release-pipeline.md`](https://github.com/Jacksunwei/agy-companion/blob/main/docs/design/release-pipeline.md)）。如果想从源码自行编译，可以看 [Build from Source](https://github.com/Jacksunwei/agy-companion/blob/main/CONTRIBUTING.md#build-from-source)。

<details>
<summary>升级、卸载、彻底清理与排查</summary>

- **升级：** 插件运行期间每小时会自动查一次更新（电脑休眠唤醒后也会顺便检查）。发现新版本时，面板顶部会弹出 **Update Available**，用 `npx` 或 `uvx` 安装的可以直接点一下升级。平时点 **Check for updates**（或版本号标签）也能手动查；不想让它在后台自动查，可以去 **Settings → Advanced → Auto-check for updates** 关掉（手动检查仍保留），或者设环境变量 `AGY_COMPANION_NO_UPDATE_CHECK=1` 彻底禁用。当然，直接在终端重跑 `npx -y agy-companion@latest install` 或 `uvx --refresh agy-companion install` 也一样能升。
- **卸载（保留配置和历史用量）：**
  ```bash
  npx -y agy-companion@latest uninstall
  # 如果 agy-companion 已经在 $PATH 里，直接跑：
  agy-companion uninstall
  ```
- **彻底清理（连配置、凭据、历史用量和日志一起删掉）：**
  ```bash
  npx -y agy-companion@latest uninstall --purge
  ```
- **临时启动一次（不改 Shell 配置）：** `agy-companion launch`
- **Antigravity CLI 与 `agy --hub`（`agyc`）：** 安装后直接运行 `agyc`、`agyc --hub` 或 `agyc -p "..."`（不改动 `.bashrc`/`.zshrc`），与桌面端共享 `:24141` 代理；运行 `agy-companion ui` 可在浏览器打开独立监控与设置面板（`--no-open` 或 SSH 下会自动打印 `ssh -L` 端口转发指令）。
- **环境排查：** `agy-companion doctor`

安装和生命周期细节见 [`docs/design/dock-launcher-and-install.md`](https://github.com/Jacksunwei/agy-companion/blob/main/docs/design/dock-launcher-and-install.md) 和 [`plugin/README.md`](https://github.com/Jacksunwei/agy-companion/blob/main/plugin/README.md)。

</details>

---

## 使用方法

1. **重启 Antigravity** — 彻底退出（macOS 按 `Cmd+Q`）再重新打开，让本地插件加载起来（Windows 从开始菜单打开 **Antigravity (Companion)**）。使用命令行或 Web 面板时，直接运行 `agyc` / `agyc --hub` 并用 `agy-companion ui` 打开浏览器面板即可。
2. **打开侧边面板** — 点顶部 **页面菜单 → Plugins → Antigravity Companion**（或在左侧栏进 **Plugins**），或在终端运行 `agy-companion ui`。
3. **按需接入账号** — 一键登录 **ChatGPT**，填入 **OpenCode Go**、**Ollama Cloud**、**OpenRouter**、**Gemini API** 的 Key，开启**本地 Ollama**（免 Key），或添加任意**自定义 OpenAI 兼容端点**（例如内置 **DeepSeek** 预设、中转站/网关或本地无密钥推理服务）。Antigravity 内置模型不用配置，装上就会自动出现在 **Monitor** 和 **Usage** 里。
4. **刷新开用** — 按 `⌘R`（Linux/Windows 按 `Ctrl+R`）刷新模型选择器就能切换任意已开启的模型；想省主模型额度，输入 `/lead-worker` 就能拉起 Worker 会话并行写代码、跑测试。

---

## 目前支持的功能与服务商

| 功能 / 服务商 | 接入方式 | 主要能力 |
| --- | --- | --- |
| **Antigravity 内置模型** | 自动接入（免配置） | 原生全部模型，装上即享实时 **Monitor** 与 **Usage** 统计 |
| **ChatGPT (OpenAI Codex)** | 一键登录 ChatGPT | `GPT-6.3 Astra`、`GPT-6.2 Sol`、`GPT-6.1 Terra`、`GPT-6 Luna`（`Low`–`XHigh`），实时看 5h / 周额度 |
| **OpenCode Go** | 填入 API Key | 自动同步订阅模型列表（DeepSeek、GLM、Kimi、Qwen、Claude Haiku 等），支持 Prompt 缓存与 5h / 周 / 月额度 |
| **Ollama Cloud** | 填入 API Key | 12 款精选模型（默认开 4 款），带思考强度、参考单价与套餐/充值余额 |
| **OpenRouter** | 填入 API Key | 8 款精选前沿模型 + 实时搜编程模型（可按 `Vision`、`ZDR`、`:free` 筛选），带实时单价与 **ZDR** 开关 |
| **Gemini API** | 填入 API Key | `Gemini 4 Carbon`、`4 Neon`、`Helium`、`4 Hydrogen`、`4 Argon`、`3.8 Flash`，尽量保住隐式缓存命中 |
| **本地 Ollama** | 本机服务（免 Key） | 自动发现本机模型，支持思考开关、可选 `num_ctx`，本地跑 `$0.00` |
| **自定义 OpenAI 端点** | 预设（**DeepSeek**）或 Base URL + 可选 Key | 接入 DeepSeek、中转网关（保留 `/v1`、`/v3`、`/v4` 等路径）或本机免密服务，支持 `/models` 自动发现与手动添加模型 |
| **`/lead-worker` 与 `provider_status` MCP** | 内置技能 + MCP | 派活前先查实时额度与余额，并发拉起高性价比 Worker 会话 |

<details>
<summary>模型目录与协议细节</summary>

Ollama Cloud 精选目录目前包含 **DeepSeek V4 Pro**、**DeepSeek V4.1 Flash**、**Gemma 4 31B**、**GLM-5.3**、**GLM-5.3 Flash**、**GPT-OSS 120B**、**Hy4**、**Kimi K3.1 Pro**、**MiMo V2.6 Pro**、**MiniMax M3.1 Flash**、**Mistral Large 4** 和 **Muse Spark Open**，默认开启 4 款。在模型选择器里它们会带 `(Ollama)` 后缀，标清发布方、上下文窗口和该模型实际支持的思考强度（如 `low`/`medium`/`high`/`max` 或开/关），悬停还能看到每百万 Token 的参考单价。

OpenCode Go 直接拉取 OpenCode 的公开模型目录，每隔几小时自动刷新，有新模型不用等插件发版。它们在选择器里带 `(OpenCode Go)` 后缀，默认开启 **Kimi K3.1 Pro** 和 **DeepSeek V4.1 Flash**，其余都能在 **Settings** 里按需打开。底层同时打通了 OpenAI Chat Completions、OpenAI Responses 和 Anthropic Messages API（包括只走 Messages API 的 **Claude Haiku 5.5**、**Qwen4 Max** 和 **MiniMax-M3** 等）；支持的模型会自动开启 Prompt 缓存，缓存写入 Token 也会在 Monitor 和 Usage & Costs 里单独记账，算费用时不会混进普通输入价格里。

本地 Ollama 会从本机服务（`http://127.0.0.1:11434`，免 API Key）或远程 `https://` Ollama 地址实时拉取已安装模型，在选择器里显示 `(Ollama Local)` 后缀，支持思考控制、结构化 JSON 输出和可选的 `num_ctx` 覆盖，在 Monitor 和 Usage & Costs 里按 `$0.00` 独立统计，和 Ollama Cloud 互不冲突、可以同时用。

自定义 OpenAI 兼容端点支持接入任意 `/chat/completions` 服务商或中转网关（远程强制 `https://`，`127.0.0.1`/`localhost` 支持免 API Key 的 `http://` 本地服务，如 vLLM、LM Studio、llama.cpp、LiteLLM），并内置一键 **DeepSeek** 预设（`api.deepseek.com/v1`，原生支持 DeepSeek Reasoner 多轮工具调用所需的 `reasoning_content` 回传）。Base URL 在无路径时会自动补全 `/v1`，同时完整保留 `/api/v3`、`/api/paas/v4`、`/v1beta/openai` 等自定义前缀；连接时会自动从 `GET /models` 拉取并过滤非对话模型（支持搜索筛选），若接口不支持 `/models` 也会平滑回退到手动添加模型 ID。已开启的模型会以 `<模型名> (<端点名称>)` 出现在选择器里，并在 Monitor 与 Usage & Costs 中按端点独立统计。

</details>

---

## 隐私与安全

- **纯本地运行** — 只监听本机 `127.0.0.1`，不经过任何云端中转，请求从你电脑直连对应的服务商。
- **凭据隔离存放** — API Key 和登录 Token 单独存放在本机 `0600` 权限文件中（仅当前用户可读写），不混进主配置文件。
- **绝不留存对话内容** — 本地用量数据库只记 Token 数、模型归属和耗时，绝不存任何 Prompt 或回复正文。详见 [`SECURITY.md`](https://github.com/Jacksunwei/agy-companion/blob/main/SECURITY.md)。

<details>
<summary>本地 Ollama 隐私边界说明</summary>

用 `(Ollama Local)` 模型聊天时，所有 Prompt、工具调用和回复都只在本机 `127.0.0.1` 里转一圈（`Antigravity → agy-companion → 本地 Ollama`），Companion 不会存任何对话内容。不过在 Antigravity 桌面端里，插件只负责往 `/v1internal:fetchAvailableModels` 合并模型列表并透传其余请求，Antigravity 客户端本身仍可能联网（比如登录校验、遥测或内置辅助功能）。如果你需要彻底断网隔离，建议用 `agy` CLI（`agy-companion models --json` 配 `GOOGLE_GEMINI_BASE_URL`）再叠加系统级网络隔离。

</details>

---

## 常见问题

### 会顶掉我原有的 Google Antigravity 内置模型套餐吗？

完全不会。内置模型照常保留，每一轮对话你都可以自由选内置模型，或者切到自己接进来的外部订阅。

### 还没绑外部账号，内置模型也能看实时监控和历史用量吗？

可以，装上就能用。**Monitor** 会自动记录内置模型的上下文占用、Prompt 缓存命中和子 Agent 树；**Usage** 会在本地 SQLite 里按 `Today`、`7 days`、`30 days` 汇总缓存省下的费用，以及按模型 / 项目拆解的明细。

### 刚接好或刚打开的模型，为什么选择器里没马上看到？

按一下 `⌘R`（Linux/Windows 按 `Ctrl+R`）重载 Antigravity，让它刷新缓存的模型列表就行。

---

## 参与贡献

欢迎来提 PR——尤其欢迎补充更多预设模板、自定义 Anthropic Messages 端点或 Microsoft Copilot 适配，以及打磨交互细节和多平台兼容。OpenRouter 和自定义端点（基于可复用的 `ChatCompletionAdapter`）以及 Ollama Cloud / Local 都是不错的参考。环境搭建、架构和开发约定见 [`CONTRIBUTING.md`](https://github.com/Jacksunwei/agy-companion/blob/main/CONTRIBUTING.md)，也可以直接提交 [Provider Adapter 提案](https://github.com/Jacksunwei/agy-companion/issues/new?template=provider_adapter.yml)。

---

## 觉得好用？

欢迎 [**★ 点个 Star**](https://github.com/Jacksunwei/agy-companion) 关注后续发版、也让更多人发现这个项目，也欢迎在 X（[`@jacksunwei`](https://x.com/jacksunwei)）上联系交流反馈、想法或 Antigravity 使用心得。

---

## 开源协议

基于 [Apache License 2.0](https://github.com/Jacksunwei/agy-companion/blob/main/LICENSE) 开源。
