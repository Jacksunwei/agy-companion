// Inline model-family SVG icons encoded as self-contained `data:image/svg+xml;utf8,...` URIs.
// Vector paths originate from `@lobehub/icons-static-svg` (MIT: Gemini, OpenAI, DeepSeek, Gemma,
// Z.ai, Hunyuan, Kimi, MiniMax, Mistral, Meta, Qwen, Nvidia, Ollama, Claude, OpenRouter,
// OpenCode, xAI/Grok, StepFun, LongCat, Reflection) and Simple Icons (CC0-1.0: Xiaomi). Brand marks
// and names remain trademarks of their respective owners.

use std::sync::OnceLock;

use companion_core::openrouter_family_hint;
use serde_json::{Value, json};
use url::Url;

pub(crate) const MAX_ICON_DATA_URI_BYTES: usize = 4_096;

const DATA_SVG_UTF8_PREFIX: &str = "data:image/svg+xml;utf8,";
const DATA_IMAGE_PREFIX: &str = "data:image/";
const HTTPS_PREFIX: &str = "https://";
const INK_PLACEHOLDER: &str = "__INK__";
const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ModelIconFamily {
    Gemini,
    OpenAi,
    DeepSeek,
    Gemma,
    Zai,
    Hunyuan,
    Kimi,
    Xiaomi,
    MiniMax,
    Mistral,
    Meta,
    Qwen,
    Nvidia,
    Ollama,
    Claude,
    OpenRouter,
    OpenCode,
    Xai,
    StepFun,
    LongCat,
    Reflection,
    Custom,
}

impl ModelIconFamily {
    pub(crate) const ALL: [Self; 22] = [
        Self::Gemini,
        Self::OpenAi,
        Self::DeepSeek,
        Self::Gemma,
        Self::Zai,
        Self::Hunyuan,
        Self::Kimi,
        Self::Xiaomi,
        Self::MiniMax,
        Self::Mistral,
        Self::Meta,
        Self::Qwen,
        Self::Nvidia,
        Self::Ollama,
        Self::Claude,
        Self::OpenRouter,
        Self::OpenCode,
        Self::Xai,
        Self::StepFun,
        Self::LongCat,
        Self::Reflection,
        Self::Custom,
    ];

    const fn index(self) -> usize {
        match self {
            Self::Gemini => 0,
            Self::OpenAi => 1,
            Self::DeepSeek => 2,
            Self::Gemma => 3,
            Self::Zai => 4,
            Self::Hunyuan => 5,
            Self::Kimi => 6,
            Self::Xiaomi => 7,
            Self::MiniMax => 8,
            Self::Mistral => 9,
            Self::Meta => 10,
            Self::Qwen => 11,
            Self::Nvidia => 12,
            Self::Ollama => 13,
            Self::Claude => 14,
            Self::OpenRouter => 15,
            Self::OpenCode => 16,
            Self::Xai => 17,
            Self::StepFun => 18,
            Self::LongCat => 19,
            Self::Reflection => 20,
            Self::Custom => 21,
        }
    }
}

pub(crate) const fn dual_theme_inks(
    family: ModelIconFamily,
) -> Option<(&'static str, &'static str)> {
    match family {
        ModelIconFamily::OpenAi
        | ModelIconFamily::Zai
        | ModelIconFamily::Kimi
        | ModelIconFamily::Ollama
        | ModelIconFamily::OpenRouter
        | ModelIconFamily::OpenCode
        | ModelIconFamily::Xai
        | ModelIconFamily::LongCat
        | ModelIconFamily::Custom => Some(("#18181B", "#F4F4F5")),
        ModelIconFamily::Gemma => Some(("#1D5BD6", "#5B9BFF")),
        ModelIconFamily::Xiaomi => Some(("#EA580C", "#FF6900")),
        ModelIconFamily::Qwen => Some(("#082DFF", "#7C78FF")),
        ModelIconFamily::Nvidia => Some(("#5A9312", "#74B71B")),
        ModelIconFamily::Reflection => Some(("#1E3207", "#84CC16")),
        ModelIconFamily::Gemini
        | ModelIconFamily::DeepSeek
        | ModelIconFamily::Hunyuan
        | ModelIconFamily::MiniMax
        | ModelIconFamily::Mistral
        | ModelIconFamily::Meta
        | ModelIconFamily::Claude
        | ModelIconFamily::StepFun => None,
    }
}

const fn family_svg_template(family: ModelIconFamily) -> &'static str {
    match family {
        ModelIconFamily::Gemini => {
            "<svg height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M20.616 10.835a14.147 14.147 0 01-4.45-3.001 14.111 14.111 0 01-3.678-6.452.503.503 0 00-.975 0 14.134 14.134 0 01-3.679 6.452 14.155 14.155 0 01-4.45 3.001c-.65.28-1.318.505-2.002.678a.502.502 0 000 .975c.684.172 1.35.397 2.002.677a14.147 14.147 0 014.45 3.001 14.112 14.112 0 013.679 6.453.502.502 0 00.975 0c.172-.685.397-1.351.677-2.003a14.145 14.145 0 013.001-4.45 14.113 14.113 0 016.453-3.678.503.503 0 000-.975 13.245 13.245 0 01-2.003-.678z' fill='#3186FF'/><path d='M20.616 10.835a14.147 14.147 0 01-4.45-3.001 14.111 14.111 0 01-3.678-6.452.503.503 0 00-.975 0 14.134 14.134 0 01-3.679 6.452 14.155 14.155 0 01-4.45 3.001c-.65.28-1.318.505-2.002.678a.502.502 0 000 .975c.684.172 1.35.397 2.002.677a14.147 14.147 0 014.45 3.001 14.112 14.112 0 013.679 6.453.502.502 0 00.975 0c.172-.685.397-1.351.677-2.003a14.145 14.145 0 013.001-4.45 14.113 14.113 0 016.453-3.678.503.503 0 000-.975 13.245 13.245 0 01-2.003-.678z' fill='url(#g0)'/><path d='M20.616 10.835a14.147 14.147 0 01-4.45-3.001 14.111 14.111 0 01-3.678-6.452.503.503 0 00-.975 0 14.134 14.134 0 01-3.679 6.452 14.155 14.155 0 01-4.45 3.001c-.65.28-1.318.505-2.002.678a.502.502 0 000 .975c.684.172 1.35.397 2.002.677a14.147 14.147 0 014.45 3.001 14.112 14.112 0 013.679 6.453.502.502 0 00.975 0c.172-.685.397-1.351.677-2.003a14.145 14.145 0 013.001-4.45 14.113 14.113 0 016.453-3.678.503.503 0 000-.975 13.245 13.245 0 01-2.003-.678z' fill='url(#g1)'/><path d='M20.616 10.835a14.147 14.147 0 01-4.45-3.001 14.111 14.111 0 01-3.678-6.452.503.503 0 00-.975 0 14.134 14.134 0 01-3.679 6.452 14.155 14.155 0 01-4.45 3.001c-.65.28-1.318.505-2.002.678a.502.502 0 000 .975c.684.172 1.35.397 2.002.677a14.147 14.147 0 014.45 3.001 14.112 14.112 0 013.679 6.453.502.502 0 00.975 0c.172-.685.397-1.351.677-2.003a14.145 14.145 0 013.001-4.45 14.113 14.113 0 016.453-3.678.503.503 0 000-.975 13.245 13.245 0 01-2.003-.678z' fill='url(#g2)'/><defs><linearGradient gradientUnits='userSpaceOnUse' id='g0' x1='7' x2='11' y1='15.5' y2='12'><stop stop-color='#08B962'/><stop offset='1' stop-color='#08B962' stop-opacity='0'/></linearGradient><linearGradient gradientUnits='userSpaceOnUse' id='g1' x1='8' x2='11.5' y1='5.5' y2='11'><stop stop-color='#F94543'/><stop offset='1' stop-color='#F94543' stop-opacity='0'/></linearGradient><linearGradient gradientUnits='userSpaceOnUse' id='g2' x1='3.5' x2='17.5' y1='13.5' y2='12'><stop stop-color='#FABC12'/><stop offset='.46' stop-color='#FABC12' stop-opacity='0'/></linearGradient></defs></svg>"
        }
        ModelIconFamily::OpenAi => {
            "<svg fill='__INK__' fill-rule='evenodd' height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M9.205 8.658v-2.26c0-.19.072-.333.238-.428l4.543-2.616c.619-.357 1.356-.523 2.117-.523 2.854 0 4.662 2.212 4.662 4.566 0 .167 0 .357-.024.547l-4.71-2.759a.797.797 0 00-.856 0l-5.97 3.473zm10.609 8.8V12.06c0-.333-.143-.57-.429-.737l-5.97-3.473 1.95-1.118a.433.433 0 01.476 0l4.543 2.617c1.309.76 2.189 2.378 2.189 3.948 0 1.808-1.07 3.473-2.76 4.163zM7.802 12.703l-1.95-1.142c-.167-.095-.239-.238-.239-.428V5.899c0-2.545 1.95-4.472 4.591-4.472 1 0 1.927.333 2.712.928L8.23 5.067c-.285.166-.428.404-.428.737v6.898zM12 15.128l-2.795-1.57v-3.33L12 8.658l2.795 1.57v3.33L12 15.128zm1.796 7.23c-1 0-1.927-.332-2.712-.927l4.686-2.712c.285-.166.428-.404.428-.737v-6.898l1.974 1.142c.167.095.238.238.238.428v5.233c0 2.545-1.974 4.472-4.614 4.472zm-5.637-5.303l-4.544-2.617c-1.308-.761-2.188-2.378-2.188-3.948A4.482 4.482 0 014.21 6.327v5.423c0 .333.143.571.428.738l5.947 3.449-1.95 1.118a.432.432 0 01-.476 0zm-.262 3.9c-2.688 0-4.662-2.021-4.662-4.519 0-.19.024-.38.047-.57l4.686 2.71c.286.167.571.167.856 0l5.97-3.448v2.26c0 .19-.07.333-.237.428l-4.543 2.616c-.619.357-1.356.523-2.117.523zm5.899 2.83a5.947 5.947 0 005.827-4.756C22.287 18.339 24 15.84 24 13.296c0-1.665-.713-3.282-1.998-4.448.119-.5.19-.999.19-1.498 0-3.401-2.759-5.947-5.946-5.947-.642 0-1.26.095-1.88.31A5.962 5.962 0 0010.205 0a5.947 5.947 0 00-5.827 4.757C1.713 5.447 0 7.945 0 10.49c0 1.666.713 3.283 1.998 4.448-.119.5-.19 1-.19 1.499 0 3.401 2.759 5.946 5.946 5.946.642 0 1.26-.095 1.88-.309a5.96 5.96 0 004.162 1.713z'/></svg>"
        }
        ModelIconFamily::DeepSeek => {
            "<svg height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M23.748 4.482c-.254-.124-.364.113-.512.234-.051.039-.094.09-.137.136-.372.397-.806.657-1.373.626-.829-.046-1.537.214-2.163.848-.133-.782-.575-1.248-1.247-1.548-.352-.156-.708-.311-.955-.65-.172-.241-.219-.51-.305-.774-.055-.16-.11-.323-.293-.35-.2-.031-.278.136-.356.276-.313.572-.434 1.202-.422 1.84.027 1.436.633 2.58 1.838 3.393.137.093.172.187.129.323-.082.28-.18.552-.266.833-.055.179-.137.217-.329.14a5.526 5.526 0 01-1.736-1.18c-.857-.828-1.631-1.742-2.597-2.458a11.365 11.365 0 00-.689-.471c-.985-.957.13-1.743.388-1.836.27-.098.093-.432-.779-.428-.872.004-1.67.295-2.687.684a3.055 3.055 0 01-.465.137 9.597 9.597 0 00-2.883-.102c-1.885.21-3.39 1.102-4.497 2.623C.082 8.606-.231 10.684.152 12.85c.403 2.284 1.569 4.175 3.36 5.653 1.858 1.533 3.997 2.284 6.438 2.14 1.482-.085 3.133-.284 4.994-1.86.47.234.962.327 1.78.397.63.059 1.236-.03 1.705-.128.735-.156.684-.837.419-.961-2.155-1.004-1.682-.595-2.113-.926 1.096-1.296 2.746-2.642 3.392-7.003.05-.347.007-.565 0-.845-.004-.17.035-.237.23-.256a4.173 4.173 0 001.545-.475c1.396-.763 1.96-2.015 2.093-3.517.02-.23-.004-.467-.247-.588zM11.581 18c-2.089-1.642-3.102-2.183-3.52-2.16-.392.024-.321.471-.235.763.09.288.207.486.371.739.114.167.192.416-.113.603-.673.416-1.842-.14-1.897-.167-1.361-.802-2.5-1.86-3.301-3.307-.774-1.393-1.224-2.887-1.298-4.482-.02-.386.093-.522.477-.592a4.696 4.696 0 011.529-.039c2.132.312 3.946 1.265 5.468 2.774.868.86 1.525 1.887 2.202 2.891.72 1.066 1.494 2.082 2.48 2.914.348.292.625.514.891.677-.802.09-2.14.11-3.054-.614zm1-6.44a.306.306 0 01.415-.287.302.302 0 01.2.288.306.306 0 01-.31.307.303.303 0 01-.304-.308zm3.11 1.596c-.2.081-.399.151-.59.16a1.245 1.245 0 01-.798-.254c-.274-.23-.47-.358-.552-.758a1.73 1.73 0 01.016-.588c.07-.327-.008-.537-.239-.727-.187-.156-.426-.199-.688-.199a.559.559 0 01-.254-.078c-.11-.054-.2-.19-.114-.358.028-.054.16-.186.192-.21.356-.202.767-.136 1.146.016.352.144.618.408 1.001.782.391.451.462.576.685.914.176.265.336.537.445.848.067.195-.019.354-.25.452z' fill='#4D6BFE'/></svg>"
        }
        ModelIconFamily::Gemma => {
            "<svg fill='__INK__' fill-rule='evenodd' height='24' stroke='__INK__' stroke-linejoin='round' stroke-width='0.8' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M12.34 5.953a8.233 8.233 0 01-.247-1.125V3.72a8.25 8.25 0 015.562 2.232H12.34zm-.69 0c.113-.373.199-.755.257-1.145V3.72a8.25 8.25 0 00-5.562 2.232h5.304zm-5.433.187h5.373a7.98 7.98 0 01-.267.696 8.41 8.41 0 01-1.76 2.65L6.216 6.14zm-.264-.187H2.977v.187h2.915a8.436 8.436 0 00-2.357 5.767H0v.186h3.535a8.436 8.436 0 002.357 5.767H2.977v.186h2.976v2.977h.187v-2.915a8.436 8.436 0 005.767 2.357V24h.186v-3.535a8.436 8.436 0 005.767-2.357v2.915h.186v-2.977h2.977v-.186h-2.915a8.436 8.436 0 002.357-5.767H24v-.186h-3.535a8.436 8.436 0 00-2.357-5.767h2.915v-.187h-2.977V2.977h-.186v2.915a8.436 8.436 0 00-5.767-2.357V0h-.186v3.535A8.436 8.436 0 006.14 5.892V2.977h-.187v2.976zm6.14 14.326a8.25 8.25 0 005.562-2.233H12.34c-.108.367-.19.743-.247 1.126v1.107zm-.186-1.087a8.015 8.015 0 00-.258-1.146H6.345a8.25 8.25 0 005.562 2.233v-1.087zm-8.186-7.285h1.107a8.23 8.23 0 001.125-.247V6.345a8.25 8.25 0 00-2.232 5.562zm1.087.186H3.72a8.25 8.25 0 002.232 5.562v-5.304a8.012 8.012 0 00-1.145-.258zm15.47-.186a8.25 8.25 0 00-2.232-5.562v5.315c.367.108.743.19 1.126.247h1.107zm-1.086.186c-.39.058-.772.144-1.146.258v5.304a8.25 8.25 0 002.233-5.562h-1.087zm-1.332 5.69V12.41a7.97 7.97 0 00-.696.267 8.409 8.409 0 00-2.65 1.76l3.346 3.346zm0-6.18v-5.45l-.012-.013h-5.451c.076.235.162.468.26.696a8.698 8.698 0 001.819 2.688 8.698 8.698 0 002.688 1.82c.228.097.46.183.696.259zM6.14 17.848V12.41c.235.078.468.167.696.267a8.403 8.403 0 012.688 1.799 8.404 8.404 0 011.799 2.688c.1.228.19.46.267.696H6.152l-.012-.012zm0-6.245V6.326l3.29 3.29a8.716 8.716 0 01-2.594 1.728 8.14 8.14 0 01-.696.259zm6.257 6.257h5.277l-3.29-3.29a8.716 8.716 0 00-1.728 2.594 8.135 8.135 0 00-.259.696zm-2.347-7.81a9.435 9.435 0 01-2.88 1.96 9.14 9.14 0 012.88 1.94 9.14 9.14 0 011.94 2.88 9.435 9.435 0 011.96-2.88 9.14 9.14 0 012.88-1.94 9.435 9.435 0 01-2.88-1.96 9.434 9.434 0 01-1.96-2.88 9.14 9.14 0 01-1.94 2.88z'/></svg>"
        }
        ModelIconFamily::Zai => {
            "<svg fill='__INK__' fill-rule='evenodd' height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M12.105 2L9.927 4.953H.653L2.83 2h9.276zM23.254 19.048L21.078 22h-9.242l2.174-2.952h9.244zM24 2L9.264 22H0L14.736 2H24z'/></svg>"
        }
        ModelIconFamily::Hunyuan => {
            "<svg height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><circle cx='12' cy='12' fill='#0055E9' r='12'/><path d='M12 0c.518 0 1.028.033 1.528.096A6.188 6.188 0 0112.12 12.28l-.12.001c-2.99 0-5.242 2.179-5.554 5.11-.223 2.086.353 4.412 2.242 6.146C3.672 22.1 0 17.479 0 12 0 5.373 5.373 0 12 0z' fill='#A8DFF5'/><path d='M5.286 5a2.438 2.438 0 01.682 3.38c-3.962 5.966-3.215 10.743 2.648 15.136C3.636 22.056 0 17.452 0 12c0-1.787.39-3.482 1.09-5.006.253-.435.525-.872.817-1.311A2.438 2.438 0 015.286 5z' fill='#0055E9'/><path d='M12.98.04c.272.021.543.053.81.093.583.106 1.117.254 1.538.44 6.638 2.927 8.07 10.052 1.748 15.642a4.125 4.125 0 01-5.822-.358c-1.51-1.706-1.3-4.184.357-5.822.858-.848 3.108-1.223 4.045-2.441 1.257-1.634 2.122-6.009-2.523-7.506L12.98.039z' fill='#00BCFF'/><path d='M13.528.096A6.187 6.187 0 0112 12.281a5.75 5.75 0 00-1.71.255c.147-.905.595-1.784 1.321-2.501.858-.848 3.108-1.223 4.045-2.441 1.27-1.651 2.14-6.104-2.676-7.554.184.014.367.033.548.056z' fill='#ECECEE'/></svg>"
        }
        ModelIconFamily::Kimi => {
            "<svg height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M21.846 0a1.923 1.923 0 110 3.846H20.15a.226.226 0 01-.227-.226V1.923C19.923.861 20.784 0 21.846 0z' fill='#1783FF'/><path d='M11.065 11.199l7.257-7.2c.137-.136.06-.41-.116-.41H14.3a.164.164 0 00-.117.051l-7.82 7.756c-.122.12-.302.013-.302-.179V3.82c0-.127-.083-.23-.185-.23H3.186c-.103 0-.186.103-.186.23V19.77c0 .128.083.23.186.23h2.69c.103 0 .186-.102.186-.23v-3.25c0-.069.025-.135.069-.178l2.424-2.406a.158.158 0 01.205-.023l6.484 4.772a7.677 7.677 0 003.453 1.283c.108.012.2-.095.2-.23v-3.06c0-.117-.07-.212-.164-.227a5.028 5.028 0 01-2.027-.807l-5.613-4.064c-.117-.078-.132-.279-.028-.381z' fill='__INK__'/></svg>"
        }
        ModelIconFamily::Xiaomi => {
            "<svg fill='__INK__' height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M12 0C8.016 0 4.756.255 2.493 2.516.23 4.776 0 8.033 0 12.012c0 3.98.23 7.235 2.494 9.497C4.757 23.77 8.017 24 12 24c3.983 0 7.243-.23 9.506-2.491C23.77 19.247 24 15.99 24 12.012c0-3.984-.233-7.243-2.502-9.504C19.234.252 15.978 0 12 0zM4.906 7.405h5.624c1.47 0 3.007.068 3.764.827.746.746.827 2.233.83 3.676v4.54a.15.15 0 0 1-.152.147h-1.947a.15.15 0 0 1-.152-.148V11.83c-.002-.806-.048-1.634-.464-2.051-.358-.36-1.026-.441-1.72-.458H7.158a.15.15 0 0 0-.151.147v6.98a.15.15 0 0 1-.152.148H4.906a.15.15 0 0 1-.15-.148V7.554a.15.15 0 0 1 .15-.149zm12.131 0h1.949a.15.15 0 0 1 .15.15v8.892a.15.15 0 0 1-.15.148h-1.949a.15.15 0 0 1-.151-.148V7.554a.15.15 0 0 1 .151-.149zM8.92 10.948h2.046c.083 0 .15.066.15.147v5.352a.15.15 0 0 1-.15.148H8.92a.15.15 0 0 1-.152-.148v-5.352a.15.15 0 0 1 .152-.147Z'/></svg>"
        }
        ModelIconFamily::MiniMax => {
            "<svg height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><defs><linearGradient id='g0' x1='0%' x2='100.182%' y1='50.057%' y2='50.057%'><stop offset='0%' stop-color='#E2167E'/><stop offset='100%' stop-color='#FE603C'/></linearGradient></defs><path d='M16.278 2c1.156 0 2.093.927 2.093 2.07v12.501a.74.74 0 00.744.709.74.74 0 00.743-.709V9.099a2.06 2.06 0 012.071-2.049A2.06 2.06 0 0124 9.1v6.561a.649.649 0 01-.652.645.649.649 0 01-.653-.645V9.1a.762.762 0 00-.766-.758.762.762 0 00-.766.758v7.472a2.037 2.037 0 01-2.048 2.026 2.037 2.037 0 01-2.048-2.026v-12.5a.785.785 0 00-.788-.753.785.785 0 00-.789.752l-.001 15.904A2.037 2.037 0 0113.441 22a2.037 2.037 0 01-2.048-2.026V18.04c0-.356.292-.645.652-.645.36 0 .652.289.652.645v1.934c0 .263.142.506.372.638.23.131.514.131.744 0a.734.734 0 00.372-.638V4.07c0-1.143.937-2.07 2.093-2.07zm-5.674 0c1.156 0 2.093.927 2.093 2.07v11.523a.648.648 0 01-.652.645.648.648 0 01-.652-.645V4.07a.785.785 0 00-.789-.78.785.785 0 00-.789.78v14.013a2.06 2.06 0 01-2.07 2.048 2.06 2.06 0 01-2.071-2.048V9.1a.762.762 0 00-.766-.758.762.762 0 00-.766.758v3.8a2.06 2.06 0 01-2.071 2.049A2.06 2.06 0 010 12.9v-1.378c0-.357.292-.646.652-.646.36 0 .653.29.653.646V12.9c0 .418.343.757.766.757s.766-.339.766-.757V9.099a2.06 2.06 0 012.07-2.048 2.06 2.06 0 012.071 2.048v8.984c0 .419.343.758.767.758.423 0 .766-.339.766-.758V4.07c0-1.143.937-2.07 2.093-2.07z' fill='url(#g0)' fill-rule='nonzero'/></svg>"
        }
        ModelIconFamily::Mistral => {
            "<svg height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M3.428 3.4h3.429v3.428H3.428V3.4zm13.714 0h3.43v3.428h-3.43V3.4z' fill='#FFD800'/><path d='M3.428 6.828h6.857v3.429H3.429V6.828zm10.286 0h6.857v3.429h-6.857V6.828z' fill='#FFAF00'/><path d='M3.428 10.258h17.144v3.428H3.428v-3.428z' fill='#FF8205'/><path d='M3.428 13.686h3.429v3.428H3.428v-3.428zm6.858 0h3.429v3.428h-3.429v-3.428zm6.856 0h3.43v3.428h-3.43v-3.428z' fill='#FA500F'/><path d='M0 17.114h10.286v3.429H0v-3.429zm13.714 0H24v3.429H13.714v-3.429z' fill='#E10500'/></svg>"
        }
        ModelIconFamily::Meta => {
            "<svg fill='#0081FB' fill-rule='evenodd' height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M6.897 4c1.915 0 3.516.932 5.43 3.376l.282-.373c.19-.246.383-.484.58-.71l.313-.35C14.588 4.788 15.792 4 17.225 4c1.273 0 2.469.557 3.491 1.516l.218.213c1.73 1.765 2.917 4.71 3.053 8.026l.011.392.002.25c0 1.501-.28 2.759-.818 3.7l-.14.23-.108.153c-.301.42-.664.758-1.086 1.009l-.265.142-.087.04a3.493 3.493 0 01-.302.118 4.117 4.117 0 01-1.33.208c-.524 0-.996-.067-1.438-.215-.614-.204-1.163-.56-1.726-1.116l-.227-.235c-.753-.812-1.534-1.976-2.493-3.586l-1.43-2.41-.544-.895-1.766 3.13-.343.592C7.597 19.156 6.227 20 4.356 20c-1.21 0-2.205-.42-2.936-1.182l-.168-.184c-.484-.573-.837-1.311-1.043-2.189l-.067-.32a8.69 8.69 0 01-.136-1.288L0 14.468c.002-.745.06-1.49.174-2.23l.1-.573c.298-1.53.828-2.958 1.536-4.157l.209-.34c1.177-1.83 2.789-3.053 4.615-3.16L6.897 4zm-.033 2.615l-.201.01c-.83.083-1.606.673-2.252 1.577l-.138.199-.01.018c-.67 1.017-1.185 2.378-1.456 3.845l-.004.022a12.591 12.591 0 00-.207 2.254l.002.188c.004.18.017.36.04.54l.043.291c.092.503.257.908.486 1.208l.117.137c.303.323.698.492 1.17.492 1.1 0 1.796-.676 3.696-3.641l2.175-3.4.454-.701-.139-.198C9.11 7.3 8.084 6.616 6.864 6.616zm10.196-.552l-.176.007c-.635.048-1.223.359-1.82.933l-.196.198c-.439.462-.887 1.064-1.367 1.807l.266.398c.18.274.362.56.55.858l.293.475 1.396 2.335.695 1.114c.583.926 1.03 1.6 1.408 2.082l.213.262c.282.326.529.54.777.673l.102.05c.227.1.457.138.718.138.176.002.35-.023.518-.073.338-.104.61-.32.813-.637l.095-.163.077-.162c.194-.459.29-1.06.29-1.785l-.006-.449c-.08-2.871-.938-5.372-2.2-6.798l-.176-.189c-.67-.683-1.444-1.074-2.27-1.074z'/></svg>"
        }
        ModelIconFamily::Qwen => {
            "<svg height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M19.713 2.825h-5.907c0-.251-.066-.503-.196-.728L12.819.728A1.46 1.46 0 0 0 11.559 0h-1.58c-.52 0-1 .275-1.26.728l-2.42 4.19a1.45 1.45 0 0 0 0 1.453l.791 1.37c.26.448.74.727 1.26.727h11.36c.52 0 1-.275 1.26-.728l.79-1.37a1.45 1.45 0 0 0 0-1.451l-.79-1.37a1.46 1.46 0 0 0-1.26-.728zM.195 9.905l2.951 5.115a1.46 1.46 0 0 0-.531.531l-.791 1.37a1.45 1.45 0 0 0 0 1.452l.79 1.37c.26.448.74.727 1.26.727h4.84c.52 0 1-.275 1.26-.728l.79-1.37a1.45 1.45 0 0 0 0-1.451L5.086 7.083a1.46 1.46 0 0 0-1.26-.728h-1.58c-.52 0-1 .276-1.26.728l-.79 1.37a1.45 1.45 0 0 0 0 1.452m15.888 13.367 2.951-5.115c.217.125.469.196.728.196h1.582c.52 0 1-.275 1.26-.728l.79-1.37a1.45 1.45 0 0 0 0-1.451l-2.42-4.191a1.46 1.46 0 0 0-1.259-.728h-1.582c-.52 0-1 .276-1.259.728l-5.678 9.838a1.45 1.45 0 0 0 0 1.452l.79 1.37c.26.448.74.727 1.26.727h1.582c.52 0 1-.275 1.26-.728z' fill='__INK__'/></svg>"
        }
        ModelIconFamily::Nvidia => {
            "<svg height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M10.212 8.976V7.62c.127-.01.256-.017.388-.021 3.596-.117 5.957 3.184 5.957 3.184s-2.548 3.647-5.282 3.647a3.227 3.227 0 01-1.063-.175v-4.109c1.4.174 1.681.812 2.523 2.258l1.873-1.627a4.905 4.905 0 00-3.67-1.846 6.594 6.594 0 00-.729.044m0-4.476v2.025c.13-.01.259-.019.388-.024 5.002-.174 8.261 4.226 8.261 4.226s-3.743 4.69-7.643 4.69c-.338 0-.675-.031-1.007-.092v1.25c.278.038.558.057.838.057 3.629 0 6.253-1.91 8.794-4.169.421.347 2.146 1.193 2.501 1.564-2.416 2.083-8.048 3.763-11.24 3.763-.308 0-.603-.02-.894-.048V19.5H24v-15H10.21zm0 9.756v1.068c-3.356-.616-4.287-4.21-4.287-4.21a7.173 7.173 0 014.287-2.138v1.172h-.005a3.182 3.182 0 00-2.502 1.178s.615 2.276 2.507 2.931m-5.961-3.3c1.436-1.935 3.604-3.148 5.961-3.336V6.523C5.81 6.887 2 10.723 2 10.723s2.158 6.427 8.21 7.015v-1.166C5.77 16 4.25 10.958 4.25 10.958h-.002z' fill='__INK__' fill-rule='nonzero'/></svg>"
        }
        ModelIconFamily::Ollama => {
            "<svg fill='__INK__' fill-rule='evenodd' height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M7.905 1.09c.216.085.411.225.588.41.295.306.544.744.734 1.263.191.522.315 1.1.362 1.68a5.054 5.054 0 012.049-.636l.051-.004c.87-.07 1.73.087 2.48.474.101.053.2.11.297.17.05-.569.172-1.134.36-1.644.19-.52.439-.957.733-1.264a1.67 1.67 0 01.589-.41c.257-.1.53-.118.796-.042.401.114.745.368 1.016.737.248.337.434.769.561 1.287.23.934.27 2.163.115 3.645l.053.04.026.019c.757.576 1.284 1.397 1.563 2.35.435 1.487.216 3.155-.534 4.088l-.018.021.002.003c.417.762.67 1.567.724 2.4l.002.03c.064 1.065-.2 2.137-.814 3.19l-.007.01.01.024c.472 1.157.62 2.322.438 3.486l-.006.039a.651.651 0 01-.747.536.648.648 0 01-.54-.742c.167-1.033.01-2.069-.48-3.123a.643.643 0 01.04-.617l.004-.006c.604-.924.854-1.83.8-2.72-.046-.779-.325-1.544-.8-2.273a.644.644 0 01.18-.886l.009-.006c.243-.159.467-.565.58-1.12a4.229 4.229 0 00-.095-1.974c-.205-.7-.58-1.284-1.105-1.683-.595-.454-1.383-.673-2.38-.61a.653.653 0 01-.632-.371c-.314-.665-.772-1.141-1.343-1.436a3.288 3.288 0 00-1.772-.332c-1.245.099-2.343.801-2.67 1.686a.652.652 0 01-.61.425c-1.067.002-1.893.252-2.497.703-.522.39-.878.935-1.066 1.588a4.07 4.07 0 00-.068 1.886c.112.558.331 1.02.582 1.269l.008.007c.212.207.257.53.109.785-.36.622-.629 1.549-.673 2.44-.05 1.018.186 1.902.719 2.536l.016.019a.643.643 0 01.095.69c-.576 1.236-.753 2.252-.562 3.052a.652.652 0 01-1.269.298c-.243-1.018-.078-2.184.473-3.498l.014-.035-.008-.012a4.339 4.339 0 01-.598-1.309l-.005-.019a5.764 5.764 0 01-.177-1.785c.044-.91.278-1.842.622-2.59l.012-.026-.002-.002c-.293-.418-.51-.953-.63-1.545l-.005-.024a5.352 5.352 0 01.093-2.49c.262-.915.777-1.701 1.536-2.269.06-.045.123-.09.186-.132-.159-1.493-.119-2.73.112-3.67.127-.518.314-.95.562-1.287.27-.368.614-.622 1.015-.737.266-.076.54-.059.797.042zm4.116 9.09c.936 0 1.8.313 2.446.855.63.527 1.005 1.235 1.005 1.94 0 .888-.406 1.58-1.133 2.022-.62.375-1.451.557-2.403.557-1.009 0-1.871-.259-2.493-.734-.617-.47-.963-1.13-.963-1.845 0-.707.398-1.417 1.056-1.946.668-.537 1.55-.849 2.485-.849zm0 .896a3.07 3.07 0 00-1.916.65c-.461.37-.722.835-.722 1.25 0 .428.21.829.61 1.134.455.347 1.124.548 1.943.548.799 0 1.473-.147 1.932-.426.463-.28.7-.686.7-1.257 0-.423-.246-.89-.683-1.256-.484-.405-1.14-.643-1.864-.643zm.662 1.21l.004.004c.12.151.095.37-.056.49l-.292.23v.446a.375.375 0 01-.376.373.375.375 0 01-.376-.373v-.46l-.271-.218a.347.347 0 01-.052-.49.353.353 0 01.494-.051l.215.172.22-.174a.353.353 0 01.49.051zm-5.04-1.919c.478 0 .867.39.867.871a.87.87 0 01-.868.871.87.87 0 01-.867-.87.87.87 0 01.867-.872zm8.706 0c.48 0 .868.39.868.871a.87.87 0 01-.868.871.87.87 0 01-.867-.87.87.87 0 01.867-.872zM7.44 2.3l-.003.002a.659.659 0 00-.285.238l-.005.006c-.138.189-.258.467-.348.832-.17.692-.216 1.631-.124 2.782.43-.128.899-.208 1.404-.237l.01-.001.019-.034c.046-.082.095-.161.148-.239.123-.771.022-1.692-.253-2.444-.134-.364-.297-.65-.453-.813a.628.628 0 00-.107-.09L7.44 2.3zm9.174.04l-.002.001a.628.628 0 00-.107.09c-.156.163-.32.45-.453.814-.29.794-.387 1.776-.23 2.572l.058.097.008.014h.03a5.184 5.184 0 011.466.212c.086-1.124.038-2.043-.128-2.722-.09-.365-.21-.643-.349-.832l-.004-.006a.659.659 0 00-.285-.239h-.004z'/></svg>"
        }
        ModelIconFamily::Claude => {
            "<svg height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M4.709 15.955l4.72-2.647.08-.23-.08-.128H9.2l-.79-.048-2.698-.073-2.339-.097-2.266-.122-.571-.121L0 11.784l.055-.352.48-.321.686.06 1.52.103 2.278.158 1.652.097 2.449.255h.389l.055-.157-.134-.098-.103-.097-2.358-1.596-2.552-1.688-1.336-.972-.724-.491-.364-.462-.158-1.008.656-.722.881.06.225.061.893.686 1.908 1.476 2.491 1.833.365.304.145-.103.019-.073-.164-.274-1.355-2.446-1.446-2.49-.644-1.032-.17-.619a2.97 2.97 0 01-.104-.729L6.283.134 6.696 0l.996.134.42.364.62 1.414 1.002 2.229 1.555 3.03.456.898.243.832.091.255h.158V9.01l.128-1.706.237-2.095.23-2.695.08-.76.376-.91.747-.492.584.28.48.685-.067.444-.286 1.851-.559 2.903-.364 1.942h.212l.243-.242.985-1.306 1.652-2.064.73-.82.85-.904.547-.431h1.033l.76 1.129-.34 1.166-1.064 1.347-.881 1.142-1.264 1.7-.79 1.36.073.11.188-.02 2.856-.606 1.543-.28 1.841-.315.833.388.091.395-.328.807-1.969.486-2.309.462-3.439.813-.042.03.049.061 1.549.146.662.036h1.622l3.02.225.79.522.474.638-.079.485-1.215.62-1.64-.389-3.829-.91-1.312-.329h-.182v.11l1.093 1.068 2.006 1.81 2.509 2.33.127.578-.322.455-.34-.049-2.205-1.657-.851-.747-1.926-1.62h-.128v.17l.444.649 2.345 3.521.122 1.08-.17.353-.608.213-.668-.122-1.374-1.925-1.415-2.167-1.143-1.943-.14.08-.674 7.254-.316.37-.729.28-.607-.461-.322-.747.322-1.476.389-1.924.315-1.53.286-1.9.17-.632-.012-.042-.14.018-1.434 1.967-2.18 2.945-1.726 1.845-.414.164-.717-.37.067-.662.401-.589 2.388-3.036 1.44-1.882.93-1.086-.006-.158h-.055L4.132 18.56l-1.13.146-.487-.456.061-.746.231-.243 1.908-1.312-.006.006z' fill='#D97757'/></svg>"
        }
        ModelIconFamily::OpenRouter => {
            "<svg fill='__INK__' height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M16.8 2.5L23 6.1l-6.2 3.6V7.3h-2.1c-1.8 0-3.1.9-4.1 2.6l-.8 1.4c1 .4 1.9 1.1 2.5 2.1l.4.7c.7 1.2 1.6 1.8 2.8 1.8h1.3v-2.4l6.2 3.6-6.2 3.6v-2.4h-1.3c-2.2 0-3.8-1-5-3l-.7-1.2c-.8-1.3-1.7-1.9-3-1.9H1v-2.4h5.8c1.3 0 2.2-.6 3-1.9l.7-1.2c1.2-2 2.8-3 5-3h1.3V2.5z'/></svg>"
        }
        ModelIconFamily::OpenCode => {
            "<svg fill-rule='evenodd' height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M8 10h8v8H8z' fill='#71717A'/><path d='M16 6H8v12h8V6zm4 16H4V2h16v20z' fill='__INK__'/></svg>"
        }
        ModelIconFamily::Xai => {
            "<svg fill='__INK__' fill-rule='evenodd' height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M9.27 15.29l7.978-5.897c.391-.29.95-.177 1.137.272.98 2.369.542 5.215-1.41 7.169-1.951 1.954-4.667 2.382-7.149 1.406l-2.711 1.257c3.889 2.661 8.611 2.003 11.562-.953 2.341-2.344 3.066-5.539 2.388-8.42l.006.007c-.983-4.232.242-5.924 2.75-9.383.06-.082.12-.164.179-.248l-3.301 3.305v-.01L9.267 15.292M7.623 16.723c-2.792-2.67-2.31-6.801.071-9.184 1.761-1.763 4.647-2.483 7.166-1.425l2.705-1.25a7.808 7.808 0 00-1.829-1A8.975 8.975 0 005.984 5.83c-2.533 2.536-3.33 6.436-1.962 9.764 1.022 2.487-.653 4.246-2.34 6.022-.599.63-1.199 1.259-1.682 1.925l7.62-6.815'/></svg>"
        }
        ModelIconFamily::StepFun => {
            "<svg height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M22.012 0h1.032v.927H24v.968h-.956V3.78h-1.032V1.896h-1.878v-.97h1.878V0zM2.6 12.371V1.87h.969v10.502h-.97zm10.423.66h10.95v.918h-6.208v9.579h-4.742V13.03zM5.629 3.333v12.356H0v4.51h10.386V8L20.859 8l-.003-4.668-15.227.001z' fill='url(#g0)' fill-rule='evenodd'/><defs><linearGradient gradientUnits='userSpaceOnUse' id='g0' x1='1.646' x2='18.342' y1='1.916' y2='22.091'><stop stop-color='#01A9FF'/><stop offset='1' stop-color='#0160FF'/></linearGradient></defs></svg>"
        }
        ModelIconFamily::LongCat => {
            "<svg fill='__INK__' height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M.507 19.883a.507.507 0 01-.489-.642L4.29 3.745a1.013 1.013 0 011.533-.578l5.622 3.687a1.013 1.013 0 001.11 0L18.2 3.165a1.013 1.013 0 011.532.58l4.25 15.497a.506.506 0 01-.49.64H18.07a6.297 6.297 0 001.53-4.115v-.177a6.09 6.09 0 00-1.513-4.017l-.697-3.495a.438.438 0 00-.694-.266L14.07 9.781a.748.748 0 01-.654.121 5.156 5.156 0 00-2.833 0 .746.746 0 01-.653-.121L7.302 7.81a.435.435 0 00-.688.269l-.675 3.652a5.36 5.36 0 00-1.539 3.76v.333c0 1.474.527 2.9 1.488 4.02l.032.038H.507z' fill='#29E154' fill-rule='evenodd'/><path d='M9.213 16.843h1.52v-3.546h-1.29l-.23 3.546zm5.573 0h-1.52v-3.546h1.29l.23 3.546z'/></svg>"
        }
        ModelIconFamily::Reflection => {
            "<svg fill='__INK__' height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M24 12a5.718 5.718 0 1 1-11.437 0A5.718 5.718 0 0 1 24 12M5.718 6.282a5.718 5.718 0 1 0 0 11.436 5.718 5.718 0 0 0 0-11.436M10.31 12a4.591 4.591 0 1 1-9.182 0 4.591 4.591 0 0 1 9.182 0'/></svg>"
        }
        ModelIconFamily::Custom => {
            "<svg fill='__INK__' height='24' viewBox='0 0 24 24' width='24' xmlns='http://www.w3.org/2000/svg'><path d='M12 2L3.5 6.9v10.2L12 22l8.5-4.9V6.9L12 2zm0 2.3l6.5 3.75v7.9L12 19.7l-6.5-3.75v-7.9L12 4.3z'/><circle cx='12' cy='12' r='3'/></svg>"
        }
    }
}

/// Encodes an SVG string into `data:image/svg+xml;utf8,<percent-encoded>`,
/// percent-encoding every byte `b` where
/// `b <= 0x20 || b >= 0x7F || matches!(b, b'%' | b'#' | b'<' | b'>' | b'"' | b'?')`
/// as uppercase `%XX`.
pub(crate) fn svg_to_data_uri(svg: &str) -> String {
    let mut out = String::with_capacity(DATA_SVG_UTF8_PREFIX.len() + svg.len() + svg.len() / 4);
    out.push_str(DATA_SVG_UTF8_PREFIX);
    for &b in svg.as_bytes() {
        if b <= 0x20 || b >= 0x7F || matches!(b, b'%' | b'#' | b'<' | b'>' | b'"' | b'?') {
            out.push('%');
            out.push(char::from(HEX_UPPER[usize::from(b >> 4)]));
            out.push(char::from(HEX_UPPER[usize::from(b & 0x0F)]));
        } else {
            out.push(char::from(b));
        }
    }
    out
}

fn strip_ascii_case_insensitive_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        s.get(prefix.len()..)
    } else {
        None
    }
}

fn is_valid_image_subtype(subtype: &str) -> bool {
    let mut bytes = subtype.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
}

/// Mirrors Antigravity Hub `main.js` `sr()` + `nlc()` + `oV()` URI validation.
pub(crate) fn is_valid_antigravity_icon_uri(raw: &str) -> bool {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return false;
    }
    let trimmed = raw.trim_matches(char::is_whitespace);
    if trimmed.is_empty() {
        return false;
    }

    if let Some(rest) = strip_ascii_case_insensitive_prefix(trimmed, DATA_IMAGE_PREFIX) {
        let Some((hdr, body)) = rest.split_once(',') else {
            return false;
        };
        if hdr.is_empty() || body.is_empty() || hdr.chars().any(char::is_whitespace) {
            return false;
        }
        let mut segments = hdr.split(';');
        let Some(subtype) = segments.next() else {
            return false;
        };
        if !is_valid_image_subtype(subtype) {
            return false;
        }
        let is_base64 = segments.any(|param| param.eq_ignore_ascii_case("base64"));
        return !is_base64 || !body.chars().any(char::is_whitespace);
    }

    if strip_ascii_case_insensitive_prefix(trimmed, HTTPS_PREFIX).is_some()
        && !trimmed.contains('\\')
        && let Ok(parsed) = Url::parse(trimmed)
    {
        return parsed.scheme() == "https"
            && parsed.host_str().is_some_and(|host| !host.is_empty())
            && parsed.username().is_empty()
            && parsed.password().is_none();
    }

    false
}

/// Validates and normalizes an upstream `ModelDetails.iconDetails` JSON value for safe
/// forwarding to `language_server` (`protojson`) and Antigravity Hub (`qV()` / `slc()`).
pub(crate) fn sanitize_upstream_icon_details(val: Option<&Value>) -> Option<Value> {
    let obj = val?.as_object()?;
    let raw_uri = obj.get("uri")?.as_str()?;
    if !is_valid_antigravity_icon_uri(raw_uri) {
        return None;
    }
    let u_trimmed = raw_uri.trim_matches(char::is_whitespace);

    match obj.get("darkUri").or_else(|| obj.get("dark_uri")) {
        None | Some(Value::Null) => Some(json!({ "uri": u_trimmed })),
        Some(Value::String(raw_dark)) => {
            if raw_dark.bytes().any(|b| b < 0x20 || b == 0x7F) {
                return None;
            }
            let d_trimmed = raw_dark.trim_matches(char::is_whitespace);
            if d_trimmed.is_empty() {
                Some(json!({ "uri": u_trimmed }))
            } else if is_valid_antigravity_icon_uri(raw_dark) {
                Some(json!({
                    "uri": u_trimmed,
                    "darkUri": d_trimmed,
                }))
            } else {
                None
            }
        }
        Some(_) => None,
    }
}

fn is_family_slug(base: &str, slug: &str) -> bool {
    base == slug
        || base
            .strip_prefix(slug)
            .is_some_and(|rest| rest.starts_with('-'))
}

fn shared_vendor_icon_family(base: &str) -> Option<ModelIconFamily> {
    if is_family_slug(base, "deepseek") {
        Some(ModelIconFamily::DeepSeek)
    } else if base.starts_with("gemma") {
        Some(ModelIconFamily::Gemma)
    } else if is_family_slug(base, "glm") {
        Some(ModelIconFamily::Zai)
    } else if is_family_slug(base, "hy4")
        || is_family_slug(base, "hy3")
        || is_family_slug(base, "hunyuan")
    {
        Some(ModelIconFamily::Hunyuan)
    } else if base.starts_with("kimi") {
        Some(ModelIconFamily::Kimi)
    } else if is_family_slug(base, "mimo") {
        Some(ModelIconFamily::Xiaomi)
    } else if is_family_slug(base, "minimax") {
        Some(ModelIconFamily::MiniMax)
    } else if is_family_slug(base, "mistral") {
        Some(ModelIconFamily::Mistral)
    } else if is_family_slug(base, "muse") || base.starts_with("llama") {
        Some(ModelIconFamily::Meta)
    } else if base.starts_with("qwen") {
        Some(ModelIconFamily::Qwen)
    } else if is_family_slug(base, "nemotron") {
        Some(ModelIconFamily::Nvidia)
    } else if is_family_slug(base, "grok") {
        Some(ModelIconFamily::Xai)
    } else if is_family_slug(base, "step") || is_family_slug(base, "stepfun") {
        Some(ModelIconFamily::StepFun)
    } else if is_family_slug(base, "longcat") {
        Some(ModelIconFamily::LongCat)
    } else if is_family_slug(base, "beam") || is_family_slug(base, "reflection") {
        Some(ModelIconFamily::Reflection)
    } else {
        None
    }
}

fn publisher_icon_family(publisher: &str) -> Option<ModelIconFamily> {
    match publisher.trim().to_ascii_lowercase().as_str() {
        "openai" => Some(ModelIconFamily::OpenAi),
        "anthropic" => Some(ModelIconFamily::Claude),
        "google" => Some(ModelIconFamily::Gemini),
        "deepseek" => Some(ModelIconFamily::DeepSeek),
        "z.ai" => Some(ModelIconFamily::Zai),
        "alibaba" | "qwen" => Some(ModelIconFamily::Qwen),
        "moonshot" | "moonshot ai" => Some(ModelIconFamily::Kimi),
        "minimax" => Some(ModelIconFamily::MiniMax),
        "xiaomi" => Some(ModelIconFamily::Xiaomi),
        "mistral" | "mistral ai" => Some(ModelIconFamily::Mistral),
        "meta" => Some(ModelIconFamily::Meta),
        "tencent" | "hunyuan" => Some(ModelIconFamily::Hunyuan),
        "nvidia" => Some(ModelIconFamily::Nvidia),
        "xai" => Some(ModelIconFamily::Xai),
        "stepfun" => Some(ModelIconFamily::StepFun),
        "meituan" => Some(ModelIconFamily::LongCat),
        "reflection" => Some(ModelIconFamily::Reflection),
        _ => None,
    }
}

/// Normalizes an Ollama model ID (`trim()` -> ASCII case-insensitive strip of `"companion/"`
/// and `"models/"` prefixes -> `split(':').next()` -> `to_ascii_lowercase()`) and maps it
/// to its canonical [`ModelIconFamily`] using bare-or-`-` family matching.
pub(crate) fn ollama_icon_family(model_id: &str) -> ModelIconFamily {
    let mut normalized = model_id.trim();
    loop {
        if let Some(rest) = strip_ascii_case_insensitive_prefix(normalized, "companion/") {
            normalized = rest;
        } else if let Some(rest) = strip_ascii_case_insensitive_prefix(normalized, "models/") {
            normalized = rest;
        } else {
            break;
        }
    }
    let base = normalized
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    if is_family_slug(&base, "gpt-oss") {
        ModelIconFamily::OpenAi
    } else {
        shared_vendor_icon_family(&base).unwrap_or(ModelIconFamily::Ollama)
    }
}

/// Maps an OpenCode Go upstream, picker, or canonical routing model ID (stripping `companion/`,
/// `models/`, canonical `ocgo--<escaped>[~e<effort>]`, and legacy `ocgo-` prefixes) to its
/// canonical [`ModelIconFamily`], falling back to [`ModelIconFamily::OpenCode`] for models
/// without a dedicated vendor icon.
pub(crate) fn opencode_go_icon_family(model_id: &str) -> ModelIconFamily {
    opencode_go_icon_family_with_lookup(model_id, |base| {
        companion_core::find_opencode_go_model(base).and_then(|m| m.publisher)
    })
}

pub(crate) fn opencode_go_icon_family_with_lookup(
    model_id: &str,
    lookup_publisher: impl FnOnce(&str) -> Option<String>,
) -> ModelIconFamily {
    let mut normalized = model_id.trim();
    loop {
        if let Some(rest) = strip_ascii_case_insensitive_prefix(normalized, "companion/") {
            normalized = rest;
        } else if let Some(rest) = strip_ascii_case_insensitive_prefix(normalized, "models/") {
            normalized = rest;
        } else {
            break;
        }
    }
    let base = if let Ok(routed) = companion_core::parse_routing_slug(normalized)
        && routed.target.provider == companion_core::ProviderId::OpenCodeGo
    {
        routed.target.upstream_model.to_ascii_lowercase()
    } else if let Some(rest) = strip_ascii_case_insensitive_prefix(normalized, "ocgo--") {
        let canonical_lower = format!("ocgo--{}", rest.to_ascii_lowercase());
        if let Ok(routed) = companion_core::parse_routing_slug(&canonical_lower)
            && routed.target.provider == companion_core::ProviderId::OpenCodeGo
        {
            routed.target.upstream_model
        } else {
            rest.split("~e")
                .next()
                .unwrap_or("")
                .split(':')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
        }
    } else {
        let legacy = strip_ascii_case_insensitive_prefix(normalized, "ocgo-").unwrap_or(normalized);
        legacy.split(':').next().unwrap_or("").to_ascii_lowercase()
    };

    if is_family_slug(&base, "gpt")
        || is_family_slug(&base, "o1")
        || is_family_slug(&base, "o3")
        || is_family_slug(&base, "o4")
        || is_family_slug(&base, "codex")
    {
        ModelIconFamily::OpenAi
    } else if is_family_slug(&base, "claude") {
        ModelIconFamily::Claude
    } else if is_family_slug(&base, "gemini") {
        ModelIconFamily::Gemini
    } else if let Some(family) = shared_vendor_icon_family(&base) {
        family
    } else if let Some(family) = lookup_publisher(&base)
        .as_deref()
        .and_then(publisher_icon_family)
    {
        family
    } else {
        ModelIconFamily::OpenCode
    }
}

fn is_custom_family_token(base: &str, slug: &str) -> bool {
    base == slug
        || base.strip_prefix(slug).is_some_and(|rest| {
            rest.starts_with('-') || rest.starts_with('_') || rest.starts_with('.')
        })
}

fn custom_vendor_family_for_segment(seg: &str) -> Option<ModelIconFamily> {
    if is_custom_family_token(seg, "deepseek") {
        Some(ModelIconFamily::DeepSeek)
    } else if is_custom_family_token(seg, "gpt")
        || is_custom_family_token(seg, "o1")
        || is_custom_family_token(seg, "o3")
        || is_custom_family_token(seg, "o4")
        || is_custom_family_token(seg, "codex")
    {
        Some(ModelIconFamily::OpenAi)
    } else if is_custom_family_token(seg, "claude") {
        Some(ModelIconFamily::Claude)
    } else if seg.starts_with("qwen") {
        Some(ModelIconFamily::Qwen)
    } else if seg.starts_with("llama") || is_custom_family_token(seg, "meta") {
        Some(ModelIconFamily::Meta)
    } else if is_custom_family_token(seg, "mistral") || seg == "mistralai" {
        Some(ModelIconFamily::Mistral)
    } else if seg.starts_with("kimi")
        || is_custom_family_token(seg, "moonshot")
        || seg == "moonshotai"
    {
        Some(ModelIconFamily::Kimi)
    } else if is_custom_family_token(seg, "glm")
        || is_custom_family_token(seg, "zai")
        || seg == "z-ai"
    {
        Some(ModelIconFamily::Zai)
    } else if is_custom_family_token(seg, "minimax") {
        Some(ModelIconFamily::MiniMax)
    } else if is_custom_family_token(seg, "grok") || seg == "x-ai" || seg == "xai" {
        Some(ModelIconFamily::Xai)
    } else if seg.starts_with("gemma") {
        Some(ModelIconFamily::Gemma)
    } else if is_custom_family_token(seg, "gemini") {
        Some(ModelIconFamily::Gemini)
    } else {
        shared_vendor_icon_family(seg).or_else(|| publisher_icon_family(seg))
    }
}

/// Maps a Custom OpenAI-compatible upstream model ID (or canonical `custom--<eid>--<escaped>`
/// slug) to its vendor [`ModelIconFamily`], falling back to the neutral
/// [`ModelIconFamily::Custom`] (never [`ModelIconFamily::OpenCode`]).
pub(crate) fn custom_openai_icon_family(model_id: &str) -> ModelIconFamily {
    let mut normalized = model_id.trim();
    loop {
        if let Some(rest) = strip_ascii_case_insensitive_prefix(normalized, "companion/") {
            normalized = rest;
        } else if let Some(rest) = strip_ascii_case_insensitive_prefix(normalized, "models/") {
            normalized = rest;
        } else {
            break;
        }
    }
    let upstream = if let Ok(routed) = companion_core::parse_routing_slug(normalized)
        && routed.target.provider == companion_core::ProviderId::CustomOpenAi
    {
        routed.target.upstream_model.to_ascii_lowercase()
    } else {
        normalized.to_ascii_lowercase()
    };

    let (org_opt, leaf_full) = match upstream.rsplit_once('/') {
        Some((org, leaf)) => (Some(org), leaf),
        None => (None, upstream.as_str()),
    };
    let leaf = leaf_full.split(':').next().unwrap_or("");
    if let Some(family) = custom_vendor_family_for_segment(leaf) {
        return family;
    }
    if let Some(org) = org_opt {
        let org_leaf = org.rsplit('/').next().unwrap_or(org);
        if let Some(family) = custom_vendor_family_for_segment(org_leaf) {
            return family;
        }
    }
    ModelIconFamily::Custom
}

/// Maps a canonical OpenRouter model ID (`<provider>/<model>`) to its [`ModelIconFamily`].
pub(crate) fn openrouter_icon_family(canonical_id: &str) -> ModelIconFamily {
    match openrouter_family_hint(canonical_id) {
        "claude" => ModelIconFamily::Claude,
        "openai" => ModelIconFamily::OpenAi,
        "gemini" => ModelIconFamily::Gemini,
        "gemma" => ModelIconFamily::Gemma,
        "deepseek" => ModelIconFamily::DeepSeek,
        "qwen" => ModelIconFamily::Qwen,
        "meta" => ModelIconFamily::Meta,
        "mistral" => ModelIconFamily::Mistral,
        "nvidia" => ModelIconFamily::Nvidia,
        "zai" => ModelIconFamily::Zai,
        "minimax" => ModelIconFamily::MiniMax,
        "kimi" => ModelIconFamily::Kimi,
        "hunyuan" => ModelIconFamily::Hunyuan,
        "xiaomi" => ModelIconFamily::Xiaomi,
        "xai" => ModelIconFamily::Xai,
        "stepfun" => ModelIconFamily::StepFun,
        "reflection" => ModelIconFamily::Reflection,
        "longcat" => ModelIconFamily::LongCat,
        _ => ModelIconFamily::OpenRouter,
    }
}

fn build_family_icon_details(family: ModelIconFamily) -> Value {
    let template = family_svg_template(family);
    match dual_theme_inks(family) {
        None => {
            let uri = svg_to_data_uri(template);
            debug_assert!(uri.len() <= MAX_ICON_DATA_URI_BYTES);
            json!({ "uri": uri })
        }
        Some((light_ink, dark_ink)) => {
            let uri = svg_to_data_uri(&template.replace(INK_PLACEHOLDER, light_ink));
            let dark_uri = svg_to_data_uri(&template.replace(INK_PLACEHOLDER, dark_ink));
            debug_assert!(uri.len() <= MAX_ICON_DATA_URI_BYTES);
            debug_assert!(dark_uri.len() <= MAX_ICON_DATA_URI_BYTES);
            json!({
                "uri": uri,
                "darkUri": dark_uri,
            })
        }
    }
}

/// Returns cached `{"uri": "..."}` or `{"uri": "...", "darkUri": "..."}` JSON `Value` for `family`.
pub(crate) fn model_icon_details_json(family: ModelIconFamily) -> Value {
    static ICON_CACHE: OnceLock<[Value; 22]> = OnceLock::new();
    let cache = ICON_CACHE.get_or_init(|| ModelIconFamily::ALL.map(build_family_icon_details));
    cache[family.index()].clone()
}
