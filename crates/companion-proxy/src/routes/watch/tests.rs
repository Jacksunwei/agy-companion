use std::collections::HashMap;
use std::sync::Mutex;

use axum::Router;
use companion_core::{Config, NoopUsageSink};
use http::Request;
use http_body_util::BodyExt;
use tokio::sync::Notify;
use tower::ServiceExt;

use super::*;
use crate::ProxyStateOptions;
use crate::routes::build_router;
use crate::watch::{
    MAX_WATCHED_PIDS, ProcessLivenessChecker, WatchClientKind, WatchedProcessIdentity,
};

struct MockChecker {
    procs: Mutex<HashMap<u32, Option<String>>>,
    pause: Option<(Arc<Notify>, Arc<Notify>)>,
}

impl MockChecker {
    fn new(items: impl IntoIterator<Item = (u32, Option<&'static str>)>) -> Self {
        Self {
            procs: Mutex::new(
                items
                    .into_iter()
                    .map(|(p, t)| (p, t.map(str::to_string)))
                    .collect(),
            ),
            pause: None,
        }
    }

    fn kill(&self, pid: u32) {
        self.procs.lock().unwrap().remove(&pid);
    }
}

impl ProcessLivenessChecker for MockChecker {
    fn snapshot(&self, pid: u32) -> Option<WatchedProcessIdentity> {
        if let Some((entered, release)) = &self.pause {
            entered.notify_one();
            tokio::runtime::Handle::current().block_on(release.notified());
        }
        self.procs
            .lock()
            .unwrap()
            .get(&pid)
            .map(|t| WatchedProcessIdentity {
                pid,
                start_token: t.clone(),
            })
    }

    fn is_alive(&self, id: &WatchedProcessIdentity) -> bool {
        self.procs
            .lock()
            .unwrap()
            .get(&id.pid)
            .is_some_and(|t| *t == id.start_token)
    }
}

fn make_state(token: Option<&str>, checker: Arc<dyn ProcessLivenessChecker>) -> ProxyState {
    ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            env_fallback: false,
            port: Some(24555),
            control_token: token.map(str::to_string),
            liveness_checker: Some(checker),
            ..Default::default()
        },
    )
    .expect("build ProxyState")
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    tok: Option<&str>,
    ct: Option<&str>,
    body: &str,
) -> Response {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = tok {
        req = req.header(PROXY_CONTROL_TOKEN_HEADER, t);
    }
    if let Some(c) = ct {
        req = req.header(header::CONTENT_TYPE, c);
    }
    app.clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn watch_endpoints_enforce_auth_method_ct_limit_and_status_codes() {
    let pid = if std::process::id() == 4242 {
        4243
    } else {
        4242
    };
    let checker = Arc::new(MockChecker::new([(pid, Some("tok-live"))]));
    let app = build_router(make_state(Some("secret-tok"), checker.clone()));

    for (m, u) in [
        ("POST", "/_internal/watch-pid"),
        ("GET", "/_internal/watch-pids"),
        ("POST", "/_internal/prepare-handoff"),
    ] {
        let r = send(&app, m, u, None, None, "").await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            r.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );
        assert_eq!(r.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
    }
    let unset_app = build_router(make_state(None, checker.clone()));
    assert_eq!(
        send(
            &unset_app,
            "GET",
            "/_internal/watch-pids",
            Some("secret-tok"),
            None,
            ""
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );

    for (m, u) in [
        ("GET", "/_internal/watch-pid"),
        ("POST", "/_internal/watch-pids"),
        ("GET", "/_internal/prepare-handoff"),
        ("PUT", "/_internal/watch-pids"),
    ] {
        assert_eq!(
            send(&app, m, u, None, None, "").await.status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }

    let cases = [
        (
            Some("text/plain"),
            "{}".to_string(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (
            Some("application/json"),
            "x".repeat(4097),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
        (
            Some("application/json"),
            format!(r#"{{"pid":{pid},"extra":1}}"#),
            StatusCode::BAD_REQUEST,
        ),
        (
            Some("application/json"),
            format!(r#"{{"pid":{}}}"#, std::process::id()),
            StatusCode::BAD_REQUEST,
        ),
        (
            Some("application/json"),
            format!(r#"{{"pid":{pid},"start_token":"\n"}}"#),
            StatusCode::BAD_REQUEST,
        ),
        (
            Some("application/json"),
            format!(r#"{{"pid":{pid},"start_token":"wrong"}}"#),
            StatusCode::CONFLICT,
        ),
        (
            Some("application/json"),
            format!(r#"{{"pid":{}}}"#, pid + 10),
            StatusCode::GONE,
        ),
    ];
    for (ct, body, expected) in cases {
        assert_eq!(
            send(
                &app,
                "POST",
                "/_internal/watch-pid",
                Some("secret-tok"),
                ct,
                &body
            )
            .await
            .status(),
            expected
        );
    }
    let bad_cl = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/_internal/watch-pid")
                .header(PROXY_CONTROL_TOKEN_HEADER, "secret-tok")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_LENGTH, "abc")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_cl.status(), StatusCode::BAD_REQUEST);

    let r_200 = send(
        &app,
        "POST",
        "/_internal/watch-pid",
        Some("secret-tok"),
        Some("application/json"),
        &format!(r#"{{"pid":{pid},"kind":"cli_hub","start_token":"tok-live"}}"#),
    )
    .await;
    assert_eq!(r_200.status(), StatusCode::OK);
    let parsed: WatchPidResponse =
        serde_json::from_slice(&r_200.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!((parsed.port, parsed.watched_count), (24555, 1));

    let r_list = send(
        &app,
        "GET",
        "/_internal/watch-pids",
        Some("secret-tok"),
        None,
        "",
    )
    .await;
    let list: WatchPidsResponse =
        serde_json::from_slice(&r_list.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(list.ever_watched && list.entries.len() == 1);

    checker.kill(pid);
    let r_handoff = send(
        &app,
        "POST",
        "/_internal/prepare-handoff",
        Some("secret-tok"),
        Some("application/json"),
        "{}",
    )
    .await;
    let handoff: PrepareHandoffResponse =
        serde_json::from_slice(&r_handoff.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(handoff.ever_watched && handoff.entries.is_empty());

    assert_eq!(
        send(
            &app,
            "POST",
            "/_internal/watch-pid",
            Some("secret-tok"),
            Some("application/json"),
            &format!(r#"{{"pid":{pid}}}"#)
        )
        .await
        .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watch_pid_capacity_429_and_passive_in_flight_without_idle_reset() {
    let mut live: Vec<(u32, Option<&'static str>)> = (1000..1000 + (MAX_WATCHED_PIDS as u32) + 2)
        .filter(|p| *p != std::process::id())
        .take(MAX_WATCHED_PIDS + 1)
        .map(|p| (p, None))
        .collect();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut mock = MockChecker::new(live.clone());
    mock.pause = Some((Arc::clone(&entered), Arc::clone(&release)));
    let extra_pid = live.pop().unwrap().0;
    let state = make_state(Some("tok"), Arc::new(mock));
    for (p, _) in &live {
        state
            .watch_registry()
            .register(WatchEntry {
                pid: *p,
                start_token: None,
                kind: WatchClientKind::Cli,
                registered_at_ms: 1,
            })
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(25)).await;
    let idle_before = state.idle_duration();
    let app = build_router(state.clone());

    let task = tokio::spawn(async move {
        send(
            &app,
            "POST",
            "/_internal/watch-pid",
            Some("tok"),
            Some("application/json"),
            &format!(r#"{{"pid":{extra_pid}}}"#),
        )
        .await
    });
    entered.notified().await;
    assert_eq!(state.in_flight_requests(), 1);
    assert!(state.idle_duration() >= idle_before);
    release.notify_one();
    assert_eq!(task.await.unwrap().status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(state.in_flight_requests(), 0);
    assert!(state.idle_duration() >= idle_before);
}

#[tokio::test]
async fn internal_watch_routes_do_not_reset_idle_duration_while_normal_routes_do() {
    let pid = if std::process::id() == 4242 {
        4243
    } else {
        4242
    };
    let checker = Arc::new(MockChecker::new([(pid, Some("tok-live"))]));
    let state = make_state(Some("secret-tok"), checker);
    let app = build_router(state.clone());

    tokio::time::sleep(Duration::from_millis(40)).await;
    let idle_before = state.idle_duration();
    assert!(idle_before >= Duration::from_millis(30));

    let r_watch = send(
        &app,
        "POST",
        "/_internal/watch-pid",
        Some("secret-tok"),
        Some("application/json"),
        &format!(r#"{{"pid":{pid},"start_token":"tok-live"}}"#),
    )
    .await;
    assert_eq!(r_watch.status(), StatusCode::OK);
    assert!(
        state.idle_duration() >= idle_before,
        "POST /_internal/watch-pid must not reset idle_duration"
    );

    let r_list = send(
        &app,
        "GET",
        "/_internal/watch-pids",
        Some("secret-tok"),
        None,
        "",
    )
    .await;
    assert_eq!(r_list.status(), StatusCode::OK);
    assert!(
        state.idle_duration() >= idle_before,
        "GET /_internal/watch-pids must not reset idle_duration"
    );

    let r_handoff = send(
        &app,
        "POST",
        "/_internal/prepare-handoff",
        Some("secret-tok"),
        Some("application/json"),
        "{}",
    )
    .await;
    assert_eq!(r_handoff.status(), StatusCode::OK);
    assert!(
        state.idle_duration() >= idle_before,
        "POST /_internal/prepare-handoff must not reset idle_duration"
    );

    // Normal non-exempt route must reset idle_duration().
    let r_normal = send(&app, "GET", "/normal-activity-check", None, None, "").await;
    assert_eq!(r_normal.status(), StatusCode::NOT_FOUND);
    assert!(
        state.idle_duration() < idle_before,
        "normal route must reset idle_duration (expected < {idle_before:?}, got {:?})",
        state.idle_duration()
    );
}
