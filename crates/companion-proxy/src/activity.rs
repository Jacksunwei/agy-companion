use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TelemetryProvider {
    Antigravity,
    Gemini,
    OpenAiCodex,
    Ollama,
    OllamaLocal,
    OpenRouter,
    OpenCodeGo,
}

impl TelemetryProvider {
    pub const COUNT: usize = 7;

    pub const ALL: [Self; Self::COUNT] = [
        Self::Antigravity,
        Self::Gemini,
        Self::OpenAiCodex,
        Self::Ollama,
        Self::OllamaLocal,
        Self::OpenRouter,
        Self::OpenCodeGo,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::Antigravity => 0,
            Self::Gemini => 1,
            Self::OpenAiCodex => 2,
            Self::Ollama => 3,
            Self::OllamaLocal => 4,
            Self::OpenRouter => 5,
            Self::OpenCodeGo => 6,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Gemini => "gemini",
            Self::OpenAiCodex => "openai-codex",
            Self::Ollama => "ollama",
            Self::OllamaLocal => "ollama-local",
            Self::OpenRouter => "openrouter",
            Self::OpenCodeGo => "opencode-go",
        }
    }

    pub fn from_str_name(raw: &str) -> Option<Self> {
        match raw {
            "antigravity" => Some(Self::Antigravity),
            "gemini" => Some(Self::Gemini),
            "openai-codex" => Some(Self::OpenAiCodex),
            "ollama" => Some(Self::Ollama),
            "ollama-local" => Some(Self::OllamaLocal),
            "openrouter" => Some(Self::OpenRouter),
            "opencode-go" => Some(Self::OpenCodeGo),
            _ => None,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct ProviderInFlightMap {
    counts: [AtomicUsize; TelemetryProvider::COUNT],
}

impl ProviderInFlightMap {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn enter(self: &Arc<Self>, provider: TelemetryProvider) -> ProviderInFlightGuard {
        self.counts[provider.index()].fetch_add(1, Ordering::AcqRel);
        ProviderInFlightGuard {
            map: Arc::clone(self),
            provider,
        }
    }

    pub(crate) fn count(&self, provider: TelemetryProvider) -> usize {
        self.counts[provider.index()].load(Ordering::Acquire)
    }
}

pub(crate) struct ProviderInFlightGuard {
    map: Arc<ProviderInFlightMap>,
    provider: TelemetryProvider,
}

impl Drop for ProviderInFlightGuard {
    fn drop(&mut self) {
        self.map.counts[self.provider.index()].fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) struct ActivityTracker {
    in_flight: AtomicUsize,
    started_at: Instant,
    last_activity_ms: AtomicU64,
}

impl ActivityTracker {
    pub(crate) fn new() -> Self {
        Self {
            in_flight: AtomicUsize::new(0),
            started_at: Instant::now(),
            last_activity_ms: AtomicU64::new(0),
        }
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    pub(crate) fn touch(&self) {
        let now_ms = self.elapsed_ms();
        self.last_activity_ms.fetch_max(now_ms, Ordering::Release);
    }

    pub(crate) fn enter(self: &Arc<Self>) -> InFlightGuard {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        self.touch();
        InFlightGuard {
            tracker: Arc::clone(self),
        }
    }

    pub(crate) fn in_flight_requests(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    pub(crate) fn idle_duration(&self) -> Duration {
        if self.in_flight_requests() > 0 {
            return Duration::ZERO;
        }
        let now_ms = self.elapsed_ms();
        let last_ms = self.last_activity_ms.load(Ordering::Acquire);
        Duration::from_millis(now_ms.saturating_sub(last_ms))
    }
}

pub(crate) struct InFlightGuard {
    tracker: Arc<ActivityTracker>,
}

impl InFlightGuard {
    pub(crate) fn touch(&self) {
        self.tracker.touch();
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.tracker.touch();
        self.tracker.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}
