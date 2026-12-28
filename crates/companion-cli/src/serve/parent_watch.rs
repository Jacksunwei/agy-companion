use std::sync::Arc;

use tokio::sync::watch;

use crate::process::{
    HostAncestor, HostKind, WatchedProcessIdentity, current_parent_pid, find_host_ancestor,
    is_watched_process_alive, snapshot_watched_process,
};

pub(crate) const ANCESTOR_POLL_EVERY_TICKS: u32 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParentExitReason {
    OrphanedAtStartup {
        ppid: u32,
    },
    DirectParentExited {
        initial_ppid: u32,
        observed_ppid: u32,
    },
    AntigravityAncestorExited {
        ancestor_pid: u32,
    },
}

pub(crate) enum StartupParentCheck {
    Live(AdoptParentWatcher),
    AlreadyOrphaned(ParentExitReason),
}

pub(crate) enum ParentHandleOutcome {
    #[cfg_attr(windows, allow(dead_code))]
    NotApplicable,
    #[cfg_attr(not(windows), allow(dead_code))]
    Attached(watch::Receiver<bool>),
    #[cfg_attr(not(windows), allow(dead_code))]
    AlreadyOrphaned,
    #[cfg_attr(not(windows), allow(dead_code))]
    Unavailable,
}

pub(crate) trait ParentWatchPlatform: Send + Sync {
    fn current_ppid(&self) -> Option<u32>;
    fn find_host_ancestor(&self) -> Option<HostAncestor>;
    fn sidecar_fallback_host_kind(&self) -> Option<HostKind>;
    fn snapshot_process(&self, pid: u32) -> Option<WatchedProcessIdentity>;
    fn is_process_alive(&self, id: &WatchedProcessIdentity) -> bool;
    fn open_parent_handle(&self, ppid: u32) -> ParentHandleOutcome;
}

struct RealParentWatchPlatform;

impl ParentWatchPlatform for RealParentWatchPlatform {
    fn current_ppid(&self) -> Option<u32> {
        current_parent_pid()
    }

    fn find_host_ancestor(&self) -> Option<HostAncestor> {
        find_host_ancestor()
    }

    fn sidecar_fallback_host_kind(&self) -> Option<HostKind> {
        crate::sidecar_ui::SidecarUiConfig::from_env()?;
        let kind = if crate::sidecar_ui::surface::detect_sidecar_host_surface()
            == companion_ui::types::HostSurface::HubSidecar
        {
            HostKind::Hub
        } else {
            HostKind::Desktop
        };
        Some(kind)
    }

    fn snapshot_process(&self, pid: u32) -> Option<WatchedProcessIdentity> {
        snapshot_watched_process(pid)
    }

    fn is_process_alive(&self, id: &WatchedProcessIdentity) -> bool {
        is_watched_process_alive(id)
    }

    fn open_parent_handle(&self, ppid: u32) -> ParentHandleOutcome {
        #[cfg(windows)]
        {
            use crate::process::{WindowsParentOpenOutcome, open_windows_parent_handle};
            match open_windows_parent_handle(ppid) {
                WindowsParentOpenOutcome::Attached(handle) => {
                    ParentHandleOutcome::Attached(handle.exit_rx)
                }
                WindowsParentOpenOutcome::AlreadyOrphaned => ParentHandleOutcome::AlreadyOrphaned,
                WindowsParentOpenOutcome::Unavailable => ParentHandleOutcome::Unavailable,
            }
        }
        #[cfg(not(windows))]
        {
            let _ = ppid;
            ParentHandleOutcome::NotApplicable
        }
    }
}

fn is_orphaned_startup_ppid(ppid: u32) -> bool {
    #[cfg(unix)]
    {
        ppid <= 1
    }
    #[cfg(windows)]
    {
        ppid <= 4
    }
}

pub(crate) struct AdoptParentWatcher {
    platform: Arc<dyn ParentWatchPlatform>,
    initial_ppid: Option<u32>,
    watch_rx: Option<watch::Receiver<bool>>,
    fallback_parent_identity: Option<WatchedProcessIdentity>,
    host_ancestor: Option<HostAncestor>,
    antigravity_ancestor: Option<WatchedProcessIdentity>,
    tick_count: u32,
}

impl AdoptParentWatcher {
    pub(crate) async fn capture() -> StartupParentCheck {
        Self::capture_with_platform(Arc::new(RealParentWatchPlatform)).await
    }

    pub(crate) async fn capture_with_platform(
        platform: Arc<dyn ParentWatchPlatform>,
    ) -> StartupParentCheck {
        let platform_clone = Arc::clone(&platform);
        tokio::task::spawn_blocking(move || Self::capture_sync(platform_clone))
            .await
            .unwrap_or_else(|_| {
                StartupParentCheck::Live(Self {
                    platform,
                    initial_ppid: None,
                    watch_rx: None,
                    fallback_parent_identity: None,
                    host_ancestor: None,
                    antigravity_ancestor: None,
                    tick_count: 0,
                })
            })
    }

    fn capture_sync(platform: Arc<dyn ParentWatchPlatform>) -> StartupParentCheck {
        let initial_ppid = platform.current_ppid();
        let (watch_rx, fallback_parent_identity) = match initial_ppid {
            Some(ppid) if is_orphaned_startup_ppid(ppid) => {
                return StartupParentCheck::AlreadyOrphaned(ParentExitReason::OrphanedAtStartup {
                    ppid,
                });
            }
            Some(ppid) => match platform.open_parent_handle(ppid) {
                ParentHandleOutcome::AlreadyOrphaned => {
                    return StartupParentCheck::AlreadyOrphaned(
                        ParentExitReason::OrphanedAtStartup { ppid },
                    );
                }
                ParentHandleOutcome::Attached(rx) => (Some(rx), None),
                ParentHandleOutcome::Unavailable => (None, platform.snapshot_process(ppid)),
                ParentHandleOutcome::NotApplicable => (None, None),
            },
            None => (None, None),
        };

        let host_ancestor = platform.find_host_ancestor().or_else(|| {
            platform
                .sidecar_fallback_host_kind()
                .and_then(|kind| initial_ppid.map(|pid| HostAncestor { pid, kind }))
        });
        let antigravity_ancestor = match host_ancestor {
            Some(ancestor) if Some(ancestor.pid) != initial_ppid => {
                match platform.snapshot_process(ancestor.pid) {
                    Some(identity) => Some(identity),
                    None => {
                        return StartupParentCheck::AlreadyOrphaned(
                            ParentExitReason::AntigravityAncestorExited {
                                ancestor_pid: ancestor.pid,
                            },
                        );
                    }
                }
            }
            _ => None,
        };

        StartupParentCheck::Live(Self {
            platform,
            initial_ppid,
            watch_rx,
            fallback_parent_identity,
            host_ancestor,
            antigravity_ancestor,
            tick_count: 0,
        })
    }

    pub(crate) fn host_ancestor(&self) -> Option<HostAncestor> {
        self.host_ancestor
    }

    pub(crate) fn has_parent_exited_fast(&self) -> Option<ParentExitReason> {
        if let Some(ref rx) = self.watch_rx
            && *rx.borrow()
        {
            return Some(ParentExitReason::DirectParentExited {
                initial_ppid: self.initial_ppid.unwrap_or(0),
                observed_ppid: 0,
            });
        }
        #[cfg(unix)]
        if let Some(initial_ppid) = self.initial_ppid
            && let Some(observed_ppid) = self.platform.current_ppid()
            && (observed_ppid <= 1 || observed_ppid != initial_ppid)
        {
            return Some(ParentExitReason::DirectParentExited {
                initial_ppid,
                observed_ppid,
            });
        }
        None
    }

    pub(crate) async fn check_exit_on_tick(&mut self) -> Option<ParentExitReason> {
        if let Some(reason) = self.has_parent_exited_fast() {
            return Some(reason);
        }

        if self.watch_rx.is_none()
            && let Some(ref id) = self.fallback_parent_identity
        {
            let platform = Arc::clone(&self.platform);
            let id_clone = id.clone();
            let alive = tokio::task::spawn_blocking(move || platform.is_process_alive(&id_clone))
                .await
                .unwrap_or(true);
            if !alive {
                return Some(ParentExitReason::DirectParentExited {
                    initial_ppid: self.initial_ppid.unwrap_or(0),
                    observed_ppid: 0,
                });
            }
        }

        self.tick_count = self.tick_count.wrapping_add(1);
        if let Some(ref ancestor_id) = self.antigravity_ancestor
            && self.tick_count.is_multiple_of(ANCESTOR_POLL_EVERY_TICKS)
        {
            let platform = Arc::clone(&self.platform);
            let id_clone = ancestor_id.clone();
            let alive = tokio::task::spawn_blocking(move || platform.is_process_alive(&id_clone))
                .await
                .unwrap_or(true);
            if !alive {
                return Some(ParentExitReason::AntigravityAncestorExited {
                    ancestor_pid: ancestor_id.pid,
                });
            }
        }

        None
    }

    pub(crate) async fn wait_for_parent_exit(&mut self) -> ParentExitReason {
        let Some(ref mut rx) = self.watch_rx else {
            return std::future::pending::<ParentExitReason>().await;
        };
        if rx.wait_for(|&exited| exited).await.is_ok() {
            return ParentExitReason::DirectParentExited {
                initial_ppid: self.initial_ppid.unwrap_or(0),
                observed_ppid: 0,
            };
        }
        std::future::pending::<ParentExitReason>().await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use super::*;

    struct MockPlatform {
        ppid: AtomicU32,
        host_ancestor: Option<HostAncestor>,
        sidecar_fallback_host_kind: Option<HostKind>,
        ancestor_alive: AtomicBool,
        alive_checks: AtomicU32,
        handle_mode: u8, // 0 = NotApplicable, 1 = Attached, 2 = Unavailable
        watch_tx: watch::Sender<bool>,
    }

    impl MockPlatform {
        fn new(ppid: u32, ancestor_pid: Option<u32>, handle_mode: u8) -> Arc<Self> {
            Self::with_host(
                ppid,
                ancestor_pid.map(|pid| HostAncestor {
                    pid,
                    kind: HostKind::Desktop,
                }),
                None,
                handle_mode,
            )
        }

        fn with_host(
            ppid: u32,
            host_ancestor: Option<HostAncestor>,
            sidecar_fallback_host_kind: Option<HostKind>,
            handle_mode: u8,
        ) -> Arc<Self> {
            let (watch_tx, _) = watch::channel(false);
            Arc::new(Self {
                ppid: AtomicU32::new(ppid),
                host_ancestor,
                sidecar_fallback_host_kind,
                ancestor_alive: AtomicBool::new(true),
                alive_checks: AtomicU32::new(0),
                handle_mode,
                watch_tx,
            })
        }

        async fn capture_live(self: &Arc<Self>) -> AdoptParentWatcher {
            match AdoptParentWatcher::capture_with_platform(Arc::clone(self) as Arc<_>).await {
                StartupParentCheck::Live(w) => w,
                StartupParentCheck::AlreadyOrphaned(r) => panic!("expected Live, got {r:?}"),
            }
        }
    }

    impl ParentWatchPlatform for MockPlatform {
        fn current_ppid(&self) -> Option<u32> {
            Some(self.ppid.load(Ordering::SeqCst))
        }
        fn find_host_ancestor(&self) -> Option<HostAncestor> {
            self.host_ancestor
        }
        fn sidecar_fallback_host_kind(&self) -> Option<HostKind> {
            self.sidecar_fallback_host_kind
        }
        fn snapshot_process(&self, pid: u32) -> Option<WatchedProcessIdentity> {
            Some(WatchedProcessIdentity {
                pid,
                start_token: Some(format!("tok-{pid}")),
            })
        }
        fn is_process_alive(&self, _id: &WatchedProcessIdentity) -> bool {
            self.alive_checks.fetch_add(1, Ordering::SeqCst);
            self.ancestor_alive.load(Ordering::SeqCst)
        }
        fn open_parent_handle(&self, _ppid: u32) -> ParentHandleOutcome {
            match self.handle_mode {
                1 => ParentHandleOutcome::Attached(self.watch_tx.subscribe()),
                2 => ParentHandleOutcome::Unavailable,
                _ => ParentHandleOutcome::NotApplicable,
            }
        }
    }

    #[tokio::test]
    async fn startup_rejects_orphaned_ppid_and_preserves_live_exec_upgrade() {
        for ppid in [0, 1] {
            let mock = MockPlatform::new(ppid, None, 0);
            assert!(matches!(
                AdoptParentWatcher::capture_with_platform(mock).await,
                StartupParentCheck::AlreadyOrphaned(ParentExitReason::OrphanedAtStartup { ppid: p }) if p == ppid
            ));
        }

        // Normal post-exec_self_upgrade inherits live PPID 500 -> stays Live.
        let watcher = MockPlatform::new(500, Some(500), 0).capture_live().await;
        assert_eq!(watcher.has_parent_exited_fast(), None);
        assert_eq!(
            watcher.host_ancestor(),
            Some(HostAncestor {
                pid: 500,
                kind: HostKind::Desktop
            })
        );
    }

    #[tokio::test]
    async fn sidecar_fallback_distinguishes_hub_and_desktop_only_when_ancestor_missing() {
        // Ancestor lookup None + Hub fallback -> HostKind::Hub.
        let hub_fallback = MockPlatform::with_host(777, None, Some(HostKind::Hub), 0)
            .capture_live()
            .await;
        assert_eq!(
            hub_fallback.host_ancestor(),
            Some(HostAncestor {
                pid: 777,
                kind: HostKind::Hub
            })
        );

        // Ancestor lookup None + Desktop fallback (e.g. Windows Desktop sidecar) -> HostKind::Desktop.
        let desktop_fallback = MockPlatform::with_host(777, None, Some(HostKind::Desktop), 0)
            .capture_live()
            .await;
        assert_eq!(
            desktop_fallback.host_ancestor(),
            Some(HostAncestor {
                pid: 777,
                kind: HostKind::Desktop
            })
        );

        // Ancestor lookup None + no sidecar fallback -> None.
        let no_port_watcher = MockPlatform::with_host(777, None, None, 0)
            .capture_live()
            .await;
        assert_eq!(no_port_watcher.host_ancestor(), None);

        // Explicit Desktop ancestor wins even when fallback says Hub.
        let explicit_desktop = MockPlatform::with_host(
            777,
            Some(HostAncestor {
                pid: 200,
                kind: HostKind::Desktop,
            }),
            Some(HostKind::Hub),
            0,
        )
        .capture_live()
        .await;
        assert_eq!(
            explicit_desktop.host_ancestor(),
            Some(HostAncestor {
                pid: 200,
                kind: HostKind::Desktop
            })
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reparent_to_init_or_subreaper_triggers_direct_parent_exit() {
        for observed in [1, 999] {
            let mock = MockPlatform::new(500, None, 0);
            let mut watcher = mock.capture_live().await;
            assert_eq!(watcher.check_exit_on_tick().await, None);
            mock.ppid.store(observed, Ordering::SeqCst);
            let expected = Some(ParentExitReason::DirectParentExited {
                initial_ppid: 500,
                observed_ppid: observed,
            });
            assert_eq!(watcher.has_parent_exited_fast(), expected);
            assert_eq!(watcher.check_exit_on_tick().await, expected);
        }
    }

    #[tokio::test]
    async fn handle_watch_and_unavailable_fallback_detect_parent_exit() {
        let exited = ParentExitReason::DirectParentExited {
            initial_ppid: 500,
            observed_ppid: 0,
        };
        let attached_mock = MockPlatform::new(500, None, 1);
        let mut attached = attached_mock.capture_live().await;
        assert_eq!(attached.has_parent_exited_fast(), None);
        let _ = attached_mock.watch_tx.send(true);
        assert_eq!(attached.has_parent_exited_fast(), Some(exited.clone()));
        assert_eq!(attached.wait_for_parent_exit().await, exited);

        let fallback_mock = MockPlatform::new(500, None, 2);
        let mut fallback = fallback_mock.capture_live().await;
        assert_eq!(fallback.check_exit_on_tick().await, None);
        fallback_mock.ancestor_alive.store(false, Ordering::SeqCst);
        assert_eq!(fallback.check_exit_on_tick().await, Some(exited));
    }

    #[tokio::test]
    async fn distinct_ancestor_polls_on_cadence_and_same_ppid_ancestor_skips_poll() {
        let mock = MockPlatform::new(500, Some(200), 0);
        let mut watcher = mock.capture_live().await;
        assert_eq!(
            watcher.host_ancestor(),
            Some(HostAncestor {
                pid: 200,
                kind: HostKind::Desktop
            })
        );
        mock.ancestor_alive.store(false, Ordering::SeqCst);
        for _ in 0..(ANCESTOR_POLL_EVERY_TICKS - 1) {
            assert_eq!(watcher.check_exit_on_tick().await, None);
        }
        assert_eq!(mock.alive_checks.load(Ordering::SeqCst), 0);
        assert_eq!(
            watcher.check_exit_on_tick().await,
            Some(ParentExitReason::AntigravityAncestorExited { ancestor_pid: 200 })
        );
        assert_eq!(mock.alive_checks.load(Ordering::SeqCst), 1);

        let same_mock = MockPlatform::new(500, Some(500), 0);
        let mut same_watcher = same_mock.capture_live().await;
        same_mock.ancestor_alive.store(false, Ordering::SeqCst);
        for _ in 0..(ANCESTOR_POLL_EVERY_TICKS * 2) {
            assert_eq!(same_watcher.check_exit_on_tick().await, None);
        }
        assert_eq!(same_mock.alive_checks.load(Ordering::SeqCst), 0);
    }
}
