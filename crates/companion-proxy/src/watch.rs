use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use companion_core::is_printable_ascii_with_space;
pub use companion_providers::probe_client::{WatchClientKind, WatchEntry, WatchedProcessIdentity};

pub const MAX_WATCHED_PIDS: usize = 128;
pub const WATCH_PID_POLL_INTERVAL: Duration = Duration::from_millis(500);
pub const WATCH_PID_MAX_START_TOKEN_LEN: usize = 128;

pub trait ProcessLivenessChecker: Send + Sync {
    fn snapshot(&self, pid: u32) -> Option<WatchedProcessIdentity>;
    fn is_alive(&self, id: &WatchedProcessIdentity) -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterError {
    HandoffFrozen,
    ShuttingDown,
    RegistryFull,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchRegistrySnapshot {
    pub ever_watched: bool,
    pub handoff_frozen: bool,
    pub entries: Vec<WatchEntry>,
}

#[derive(Debug)]
pub struct RegistrationGuard {
    in_flight: Arc<AtomicUsize>,
}

impl Drop for RegistrationGuard {
    fn drop(&mut self) {
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Default)]
struct WatchRegistryInner {
    entries: BTreeMap<u32, WatchEntry>,
    ever_watched: bool,
    handoff_frozen: bool,
}

#[derive(Debug)]
pub struct WatchRegistry {
    inner: Mutex<WatchRegistryInner>,
    shutting_down: AtomicBool,
    in_flight: Arc<AtomicUsize>,
}

impl Default for WatchRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl WatchRegistry {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(WatchRegistryInner::default()),
            shutting_down: AtomicBool::new(false),
            in_flight: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn begin_registration(&self) -> RegistrationGuard {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        RegistrationGuard {
            in_flight: Arc::clone(&self.in_flight),
        }
    }

    pub fn in_flight_registrations(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    pub fn is_handoff_frozen(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .handoff_frozen
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    pub fn mark_shutting_down(&self) {
        self.shutting_down.store(true, Ordering::Release);
    }

    pub fn ever_watched(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ever_watched
    }

    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn snapshot(&self) -> WatchRegistrySnapshot {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        WatchRegistrySnapshot {
            ever_watched: guard.ever_watched,
            handoff_frozen: guard.handoff_frozen,
            entries: guard.entries.values().cloned().collect(),
        }
    }

    pub fn seed(&self, entries: impl IntoIterator<Item = WatchEntry>) -> usize {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut seeded = 0usize;
        for entry in entries {
            if guard.entries.len() >= MAX_WATCHED_PIDS && !guard.entries.contains_key(&entry.pid) {
                break;
            }
            guard.entries.insert(entry.pid, entry);
            seeded += 1;
        }
        if seeded > 0 {
            guard.ever_watched = true;
        }
        seeded
    }

    pub fn seed_handoff(
        &self,
        entries: impl IntoIterator<Item = WatchEntry>,
        ever_watched: bool,
    ) -> usize {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut seeded = 0usize;
        for entry in entries {
            if guard.entries.len() >= MAX_WATCHED_PIDS && !guard.entries.contains_key(&entry.pid) {
                break;
            }
            guard.entries.insert(entry.pid, entry);
            seeded += 1;
        }
        if ever_watched || seeded > 0 {
            guard.ever_watched = true;
        }
        seeded
    }

    pub fn register(&self, entry: WatchEntry) -> Result<usize, RegisterError> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(RegisterError::ShuttingDown);
        }
        if guard.handoff_frozen {
            return Err(RegisterError::HandoffFrozen);
        }
        if !guard.entries.contains_key(&entry.pid) && guard.entries.len() >= MAX_WATCHED_PIDS {
            return Err(RegisterError::RegistryFull);
        }
        guard.entries.insert(entry.pid, entry);
        guard.ever_watched = true;
        Ok(guard.entries.len())
    }

    pub fn register_or_prune(
        &self,
        entry: WatchEntry,
        checker: &dyn ProcessLivenessChecker,
    ) -> Result<usize, RegisterError> {
        match self.register(entry.clone()) {
            Ok(count) => Ok(count),
            Err(RegisterError::RegistryFull) => {
                self.prune_dead(checker);
                self.register(entry)
            }
            Err(err) => Err(err),
        }
    }

    pub fn prune_dead(&self, checker: &dyn ProcessLivenessChecker) -> usize {
        let candidates: Vec<(u32, Option<String>, i64)> = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .entries
                .values()
                .map(|e| (e.pid, e.start_token.clone(), e.registered_at_ms))
                .collect()
        };
        if candidates.is_empty() {
            return 0;
        }

        let mut dead = Vec::new();
        for (pid, start_token, registered_at_ms) in candidates {
            let id = WatchedProcessIdentity {
                pid,
                start_token: start_token.clone(),
            };
            if !checker.is_alive(&id) {
                dead.push((pid, start_token, registered_at_ms));
            }
        }
        if dead.is_empty() {
            return 0;
        }

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed = 0usize;
        for (pid, start_token, registered_at_ms) in dead {
            if let Some(current) = guard.entries.get(&pid)
                && current.start_token == start_token
                && current.registered_at_ms == registered_at_ms
            {
                guard.entries.remove(&pid);
                removed += 1;
            }
        }
        removed
    }

    pub fn freeze_for_handoff(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.handoff_frozen = true;
    }

    pub async fn wait_for_in_flight_registrations(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.in_flight_registrations() == 0 {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let step = (deadline - now).min(Duration::from_millis(5));
            tokio::time::sleep(step).await;
        }
    }

    pub fn should_shutdown(&self, watch_shutdown_enabled: bool) -> bool {
        if !watch_shutdown_enabled {
            return false;
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.ever_watched
            && guard.entries.is_empty()
            && self.in_flight.load(Ordering::Acquire) == 0
    }

    pub fn try_begin_shutdown(&self, watch_shutdown_enabled: bool) -> bool {
        if !watch_shutdown_enabled {
            return false;
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.ever_watched
            && guard.entries.is_empty()
            && self.in_flight.load(Ordering::Acquire) == 0
        {
            self.shutting_down.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }
}

pub fn validate_watch_pid(pid: u32) -> Result<(), &'static str> {
    if pid < 2 || pid > i32::MAX as u32 || pid == std::process::id() {
        return Err("invalid watch pid");
    }
    Ok(())
}

pub fn validate_start_token(raw: &str) -> Result<(), &'static str> {
    if raw.is_empty()
        || raw.trim().is_empty()
        || raw.len() > WATCH_PID_MAX_START_TOKEN_LEN
        || !is_printable_ascii_with_space(raw.as_bytes())
    {
        return Err("invalid start_token");
    }
    Ok(())
}

pub fn now_unix_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    struct FakeChecker {
        alive: Mutex<HashSet<(u32, Option<String>)>>,
    }

    impl FakeChecker {
        fn new(entries: impl IntoIterator<Item = (u32, Option<&'static str>)>) -> Self {
            Self {
                alive: Mutex::new(
                    entries
                        .into_iter()
                        .map(|(p, t)| (p, t.map(str::to_string)))
                        .collect(),
                ),
            }
        }

        fn kill(&self, pid: u32) {
            self.alive.lock().unwrap().retain(|(p, _)| *p != pid);
        }
    }

    impl ProcessLivenessChecker for FakeChecker {
        fn snapshot(&self, pid: u32) -> Option<WatchedProcessIdentity> {
            self.alive
                .lock()
                .unwrap()
                .iter()
                .find(|(p, _)| *p == pid)
                .map(|(p, t)| WatchedProcessIdentity {
                    pid: *p,
                    start_token: t.clone(),
                })
        }

        fn is_alive(&self, id: &WatchedProcessIdentity) -> bool {
            self.alive
                .lock()
                .unwrap()
                .contains(&(id.pid, id.start_token.clone()))
        }
    }

    fn make_entry(pid: u32, tok: Option<&str>, kind: WatchClientKind, ts: i64) -> WatchEntry {
        WatchEntry {
            pid,
            start_token: tok.map(str::to_string),
            kind,
            registered_at_ms: ts,
        }
    }

    #[test]
    fn seed_register_prune_and_should_shutdown_lifecycle() {
        let reg = WatchRegistry::new();
        assert!(!reg.ever_watched());
        assert!(!reg.should_shutdown(true));

        let checker = FakeChecker::new([(100, Some("t100")), (200, Some("t200"))]);
        assert_eq!(
            reg.seed([make_entry(100, Some("t100"), WatchClientKind::Desktop, 1)]),
            1
        );
        assert!(reg.ever_watched());
        assert!(!reg.should_shutdown(true));

        // In-flight registration guard blocks shutdown even if entries are empty.
        checker.kill(100);
        assert_eq!(reg.prune_dead(&checker), 1);
        {
            let _guard = reg.begin_registration();
            assert_eq!(reg.in_flight_registrations(), 1);
            assert!(!reg.should_shutdown(true));
            assert!(!reg.try_begin_shutdown(true));
        }
        assert_eq!(reg.in_flight_registrations(), 0);
        assert!(reg.should_shutdown(true));
        assert!(!reg.should_shutdown(false));

        // Re-register and check freeze + shutdown atomicity.
        assert_eq!(
            reg.register(make_entry(200, Some("t200"), WatchClientKind::Cli, 2)),
            Ok(1)
        );
        reg.freeze_for_handoff();
        assert_eq!(
            reg.register(make_entry(201, None, WatchClientKind::CliHub, 3)),
            Err(RegisterError::HandoffFrozen)
        );
        assert_eq!(reg.seed_handoff([], true), 0);
        checker.kill(200);
        assert_eq!(reg.prune_dead(&checker), 1);
        assert!(reg.try_begin_shutdown(true));
        assert!(reg.is_shutting_down());
    }

    #[test]
    fn max_watched_pids_prunes_dead_before_returning_registry_full() {
        let reg = WatchRegistry::new();
        let alive_set: Vec<(u32, Option<&'static str>)> = (10..138).map(|p| (p, None)).collect();
        let checker = FakeChecker::new(alive_set);
        for p in 10..138 {
            assert!(
                reg.register(make_entry(p, None, WatchClientKind::Cli, 1))
                    .is_ok()
            );
        }
        assert_eq!(reg.len(), MAX_WATCHED_PIDS);

        // Still 128 alive -> RegistryFull
        assert_eq!(
            reg.register_or_prune(make_entry(999, None, WatchClientKind::Cli, 2), &checker),
            Err(RegisterError::RegistryFull)
        );

        // Kill one and retry -> prunes dead and succeeds
        checker.kill(10);
        assert_eq!(
            reg.register_or_prune(make_entry(999, None, WatchClientKind::Cli, 2), &checker),
            Ok(MAX_WATCHED_PIDS)
        );
    }

    #[test]
    fn pid_and_start_token_validation_boundaries() {
        assert!(validate_watch_pid(0).is_err());
        assert!(validate_watch_pid(1).is_err());
        assert!(validate_watch_pid(std::process::id()).is_err());
        assert!(validate_watch_pid((i32::MAX as u32) + 1).is_err());
        let valid_pid = if std::process::id() == 2 { 3 } else { 2 };
        assert!(validate_watch_pid(valid_pid).is_ok());

        assert!(validate_start_token("").is_err());
        assert!(validate_start_token("   ").is_err());
        assert!(validate_start_token("bad\nline").is_err());
        assert!(validate_start_token(&"a".repeat(129)).is_err());
        assert!(validate_start_token("Mon Dec 28 07:19:19 2026").is_ok());
        assert!(validate_start_token(&"a".repeat(128)).is_ok());
    }
}
