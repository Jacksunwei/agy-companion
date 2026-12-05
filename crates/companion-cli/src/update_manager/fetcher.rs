use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use companion_core::{
    CheckErrorKind, InstallChannel, SemVer, parse_rate_limit_delay, sanitize_etag,
    validate_upstream_url,
};

pub const NPM_REGISTRY_LATEST_URL: &str = "https://registry.npmjs.org/agy-companion/latest";
pub const PYPI_SIMPLE_JSON_URL: &str = "https://pypi.org/simple/agy-companion/";
pub const GITHUB_RELEASES_LATEST_API_URL: &str =
    "https://api.github.com/repos/Jacksunwei/agy-companion/releases/latest";
pub const GITHUB_RELEASES_LATEST_WEB_URL: &str =
    "https://github.com/Jacksunwei/agy-companion/releases/latest";
pub const GITHUB_RELEASE_TAG_PREFIX: &str =
    "https://github.com/Jacksunwei/agy-companion/releases/tag/v";

pub const MAX_NPM_RESPONSE_BYTES: usize = 256 * 1024;
pub const MAX_PYPI_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_GITHUB_RESPONSE_BYTES: usize = 256 * 1024;

const REGISTRY_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REGISTRY_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

const NPM_ACCEPT_HEADER: &str = "application/json";
pub(super) const PYPI_SIMPLE_ACCEPT_HEADER: &str = "application/vnd.pypi.simple.v1+json";
pub(super) const GITHUB_API_ACCEPT_HEADER: &str = "application/vnd.github+json";

/// Result of a single upstream version check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchVersionOutcome {
    Modified {
        latest_version: String,
        etag: Option<String>,
    },
    NotModified {
        etag: Option<String>,
    },
}

/// Classified error from an upstream version check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchVersionError {
    pub kind: CheckErrorKind,
    pub message: String,
}

pub type FetchVersionFuture<'a> =
    Pin<Box<dyn Future<Output = Result<FetchVersionOutcome, FetchVersionError>> + Send + 'a>>;

/// Injectable upstream version fetcher abstraction (production HTTP client vs. deterministic mock).
pub trait VersionFetcher: Send + Sync {
    fn fetch_latest<'a>(
        &'a self,
        channel: InstallChannel,
        if_none_match: Option<&'a str>,
        wall_now_ms: u64,
    ) -> FetchVersionFuture<'a>;
}

/// Dedicated zero-idle-pool, zero-redirect, S3/S4-compliant HTTP version fetcher.
#[derive(Debug, Clone)]
pub struct HttpVersionFetcher {
    client: reqwest::Client,
    npm_url: String,
    pypi_url: String,
    github_api_url: String,
    github_web_url: String,
}

impl HttpVersionFetcher {
    pub fn new(
        user_agent: &str,
        npm_url: String,
        pypi_url: String,
        github_api_url: String,
        github_web_url: String,
    ) -> Result<Self, String> {
        let builder = reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(REGISTRY_CONNECT_TIMEOUT)
            .timeout(REGISTRY_REQUEST_TIMEOUT)
            .user_agent(user_agent);

        #[cfg(debug_assertions)]
        let builder = if [&npm_url, &pypi_url, &github_api_url, &github_web_url]
            .iter()
            .any(|u| is_loopback_http_url(u))
        {
            builder.no_proxy()
        } else {
            builder
        };

        let client = builder
            .build()
            .map_err(|err| format!("failed to build update HTTP client: {err}"))?;

        Ok(Self {
            client,
            npm_url,
            pypi_url,
            github_api_url,
            github_web_url,
        })
    }

    async fn fetch_npm(
        &self,
        if_none_match: Option<&str>,
        wall_now_ms: u64,
    ) -> Result<FetchVersionOutcome, FetchVersionError> {
        validate_update_endpoint_url(&self.npm_url, &["registry.npmjs.org"]).map_err(|msg| {
            FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: msg,
            }
        })?;
        fetch_json_endpoint(
            &self.client,
            &self.npm_url,
            NPM_ACCEPT_HEADER,
            if_none_match,
            MAX_NPM_RESPONSE_BYTES,
            wall_now_ms,
            parse_npm_version,
        )
        .await
    }

    async fn fetch_pypi(
        &self,
        if_none_match: Option<&str>,
        wall_now_ms: u64,
    ) -> Result<FetchVersionOutcome, FetchVersionError> {
        validate_update_endpoint_url(&self.pypi_url, &["pypi.org"]).map_err(|msg| {
            FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: msg,
            }
        })?;
        fetch_json_endpoint(
            &self.client,
            &self.pypi_url,
            PYPI_SIMPLE_ACCEPT_HEADER,
            if_none_match,
            MAX_PYPI_RESPONSE_BYTES,
            wall_now_ms,
            parse_pypi_version,
        )
        .await
    }

    async fn fetch_github(
        &self,
        if_none_match: Option<&str>,
        wall_now_ms: u64,
    ) -> Result<FetchVersionOutcome, FetchVersionError> {
        validate_update_endpoint_url(&self.github_api_url, &["api.github.com"]).map_err(|msg| {
            FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: msg,
            }
        })?;

        let mut req = self
            .client
            .get(&self.github_api_url)
            .header(http::header::ACCEPT, GITHUB_API_ACCEPT_HEADER);
        if let Some(etag) = if_none_match {
            req = req.header(http::header::IF_NONE_MATCH, etag);
        }

        let resp = req.send().await.map_err(|err| FetchVersionError {
            kind: CheckErrorKind::TransientOffline,
            message: format!("registry request failed: {err}"),
        })?;

        let status = resp.status();
        let etag = extract_response_etag(&resp);

        if status == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(FetchVersionOutcome::NotModified { etag });
        }

        if status == reqwest::StatusCode::FORBIDDEN
            || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        {
            let primary_err = classify_http_error_response(&resp, wall_now_ms);
            // Mandatory NAT fallback: non-redirect GET github.com/.../releases/latest -> 302 Location.
            if let Ok(fallback) = self.fetch_github_web_redirect_fallback().await {
                return Ok(fallback);
            }
            return Err(primary_err);
        }

        if status != reqwest::StatusCode::OK {
            return Err(classify_http_error_response(&resp, wall_now_ms));
        }

        let body = read_bounded_body(resp, MAX_GITHUB_RESPONSE_BYTES).await?;
        let latest_version =
            parse_github_release_version(&body).map_err(|msg| FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: msg,
            })?;
        Ok(FetchVersionOutcome::Modified {
            latest_version,
            etag,
        })
    }

    async fn fetch_github_web_redirect_fallback(
        &self,
    ) -> Result<FetchVersionOutcome, FetchVersionError> {
        validate_update_endpoint_url(&self.github_web_url, &["github.com"]).map_err(|msg| {
            FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: msg,
            }
        })?;

        let resp = self
            .client
            .get(&self.github_web_url)
            .send()
            .await
            .map_err(|err| FetchVersionError {
                kind: CheckErrorKind::TransientOffline,
                message: format!("github web fallback request failed: {err}"),
            })?;

        if resp.status() != reqwest::StatusCode::FOUND {
            return Err(FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: format!("unexpected github web fallback status {}", resp.status()),
            });
        }

        let location = resp
            .headers()
            .get(http::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: "missing Location header in github 302 fallback".to_string(),
            })?;

        let latest_version =
            parse_github_redirect_location(location).map_err(|msg| FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: msg,
            })?;

        Ok(FetchVersionOutcome::Modified {
            latest_version,
            etag: None,
        })
    }
}

impl VersionFetcher for HttpVersionFetcher {
    fn fetch_latest<'a>(
        &'a self,
        channel: InstallChannel,
        if_none_match: Option<&'a str>,
        wall_now_ms: u64,
    ) -> FetchVersionFuture<'a> {
        Box::pin(async move {
            match channel {
                InstallChannel::Npx => self.fetch_npm(if_none_match, wall_now_ms).await,
                InstallChannel::Uvx => self.fetch_pypi(if_none_match, wall_now_ms).await,
                InstallChannel::Direct | InstallChannel::Local => {
                    self.fetch_github(if_none_match, wall_now_ms).await
                }
            }
        })
    }
}

pub(super) fn is_loopback_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("http://127.0.0.1:")
        || trimmed.starts_with("http://127.0.0.1/")
        || trimmed.starts_with("http://localhost:")
        || trimmed.starts_with("http://localhost/")
}

pub fn validate_update_endpoint_url(url: &str, allowed_hosts: &[&str]) -> Result<(), String> {
    validate_upstream_url(url).map_err(|err| format!("invalid update endpoint URL: {err}"))?;
    let parsed =
        reqwest::Url::parse(url).map_err(|err| format!("invalid update endpoint URL: {err}"))?;
    let host = parsed
        .host_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "update endpoint URL missing host".to_string())?;

    if parsed.scheme() == "https" && allowed_hosts.iter().any(|h| *h == host) {
        return Ok(());
    }

    #[cfg(debug_assertions)]
    if parsed.scheme() == "http" && matches!(host.as_str(), "127.0.0.1" | "localhost") {
        return Ok(());
    }

    Err(format!(
        "update endpoint host '{host}' is not in the S3 allow-list"
    ))
}

fn extract_response_etag(resp: &reqwest::Response) -> Option<String> {
    resp.headers()
        .get(http::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .and_then(sanitize_etag)
}

fn classify_http_error_response(resp: &reqwest::Response, wall_now_ms: u64) -> FetchVersionError {
    let status = resp.status();
    let retry_after_hdr = resp
        .headers()
        .get(http::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok());
    let reset_hdr = resp
        .headers()
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok());
    let remaining_zero = resp
        .headers()
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == "0");

    let is_rate_limited = status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || (status == reqwest::StatusCode::FORBIDDEN
            && (remaining_zero || retry_after_hdr.is_some() || reset_hdr.is_some()));

    if is_rate_limited {
        let retry_after = parse_rate_limit_delay(retry_after_hdr, reset_hdr, wall_now_ms);
        return FetchVersionError {
            kind: CheckErrorKind::RateLimited { retry_after },
            message: format!("registry rate limited ({status})"),
        };
    }

    FetchVersionError {
        kind: CheckErrorKind::UpstreamError,
        message: format!("unexpected registry HTTP status {status}"),
    }
}

async fn read_bounded_body(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, FetchVersionError> {
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|err| FetchVersionError {
        kind: CheckErrorKind::TransientOffline,
        message: format!("failed reading registry response: {err}"),
    })? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: format!("registry response exceeds {max_bytes} byte limit"),
            });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn fetch_json_endpoint(
    client: &reqwest::Client,
    url: &str,
    accept_header: &str,
    if_none_match: Option<&str>,
    max_bytes: usize,
    wall_now_ms: u64,
    parser: fn(&[u8]) -> Result<String, String>,
) -> Result<FetchVersionOutcome, FetchVersionError> {
    let mut req = client.get(url).header(http::header::ACCEPT, accept_header);
    if let Some(etag) = if_none_match {
        req = req.header(http::header::IF_NONE_MATCH, etag);
    }

    let resp = req.send().await.map_err(|err| FetchVersionError {
        kind: CheckErrorKind::TransientOffline,
        message: format!("registry request failed: {err}"),
    })?;

    let status = resp.status();
    let etag = extract_response_etag(&resp);

    if status == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(FetchVersionOutcome::NotModified { etag });
    }
    if status != reqwest::StatusCode::OK {
        return Err(classify_http_error_response(&resp, wall_now_ms));
    }

    let body = read_bounded_body(resp, max_bytes).await?;
    let latest_version = parser(&body).map_err(|msg| FetchVersionError {
        kind: CheckErrorKind::UpstreamError,
        message: msg,
    })?;

    Ok(FetchVersionOutcome::Modified {
        latest_version,
        etag,
    })
}

fn parse_strict_stable_semver(raw: &str) -> Result<SemVer, String> {
    let parsed =
        SemVer::parse(raw).map_err(|err| format!("invalid remote version '{raw}': {err}"))?;
    if parsed.is_prerelease() {
        return Err(format!("ignoring remote prerelease version '{parsed}'"));
    }
    Ok(parsed)
}

pub fn parse_npm_version(body: &[u8]) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|err| format!("invalid registry JSON: {err}"))?;
    let raw_version = value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "missing npm .version string".to_string())?;
    Ok(parse_strict_stable_semver(raw_version)?.to_string())
}

fn is_pep691_file_yanked(yanked: Option<&serde_json::Value>) -> bool {
    match yanked {
        None | Some(serde_json::Value::Null) | Some(serde_json::Value::Bool(false)) => false,
        // Per PEP 691, `yanked` may be `true` OR a string carrying the yank reason.
        // Treat any non-false / non-null value as yanked (fail closed).
        Some(_) => true,
    }
}

fn extract_pypi_filename_version(filename: &str) -> Option<SemVer> {
    let lower = filename.to_ascii_lowercase();
    let rest = if lower.starts_with("agy_companion-") {
        &filename["agy_companion-".len()..]
    } else if lower.starts_with("agy-companion-") {
        &filename["agy-companion-".len()..]
    } else {
        return None;
    };

    let lower_rest = rest.to_ascii_lowercase();
    let version_str = if lower_rest.ends_with(".whl") {
        let stem = &rest[..rest.len() - ".whl".len()];
        let parts: Vec<&str> = stem.split('-').collect();
        if parts.len() >= 4 {
            // Standard PEP 427 wheel: `<ver>[-<build>]-<py>-<abi>-<platform>.whl`.
            // Strip the 3 trailing compatibility tags so hyphenated prereleases like
            // `0.2.0-dev.1-py3-none-any.whl` stay intact and get rejected as prereleases.
            let end = stem.len()
                - parts[parts.len() - 1].len()
                - parts[parts.len() - 2].len()
                - parts[parts.len() - 3].len()
                - 3;
            &stem[..end]
        } else {
            stem.split('-').next()?
        }
    } else if lower_rest.ends_with(".tar.gz") {
        &rest[..rest.len() - ".tar.gz".len()]
    } else if lower_rest.ends_with(".zip") {
        &rest[..rest.len() - ".zip".len()]
    } else {
        return None;
    };

    let parsed = SemVer::parse(version_str).ok()?;
    if parsed.is_prerelease() {
        return None;
    }
    Some(parsed)
}

pub fn parse_pypi_version(body: &[u8]) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|err| format!("invalid registry JSON: {err}"))?;

    // Primary format: PEP 691 Simple API JSON (`{"files": [...]}`).
    if let Some(files) = value.get("files").and_then(serde_json::Value::as_array) {
        let mut best: Option<SemVer> = None;
        for entry in files {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            if is_pep691_file_yanked(obj.get("yanked")) {
                continue;
            }
            let Some(filename) = obj.get("filename").and_then(serde_json::Value::as_str) else {
                continue;
            };
            if let Some(ver) = extract_pypi_filename_version(filename)
                && best.as_ref().is_none_or(|cur| ver > *cur)
            {
                best = Some(ver);
            }
        }
        return best
            .map(|v| v.to_string())
            .ok_or_else(|| "no non-yanked stable PyPI release found".to_string());
    }

    // Legacy fallback: `/pypi/agy-companion/json` `.info.{version,yanked}` shape
    // (preserves compatibility with existing debug mock registries).
    let info = value
        .get("info")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| "missing PyPI .files array or .info object".to_string())?;
    if is_pep691_file_yanked(info.get("yanked")) {
        return Err("PyPI latest release is yanked".to_string());
    }
    let raw_version = info
        .get("version")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "missing PyPI .info.version string".to_string())?;
    Ok(parse_strict_stable_semver(raw_version)?.to_string())
}

pub fn parse_github_release_version(body: &[u8]) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_slice(body)
        .map_err(|err| format!("invalid GitHub release JSON: {err}"))?;
    let obj = value
        .as_object()
        .ok_or_else(|| "GitHub release response is not a JSON object".to_string())?;
    if obj.get("draft").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err("ignoring GitHub draft release".to_string());
    }
    if obj.get("prerelease").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err("ignoring GitHub prerelease".to_string());
    }
    let raw_tag = obj
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "missing GitHub .tag_name string".to_string())?;
    let stripped = raw_tag.strip_prefix('v').unwrap_or(raw_tag);
    Ok(parse_strict_stable_semver(stripped)?.to_string())
}

pub fn parse_github_redirect_location(location: &str) -> Result<String, String> {
    let trimmed = location.trim();
    let ver_str = trimmed
        .strip_prefix(GITHUB_RELEASE_TAG_PREFIX)
        .ok_or_else(|| {
            "GitHub 302 Location does not match expected release tag prefix".to_string()
        })?;
    Ok(parse_strict_stable_semver(ver_str)?.to_string())
}

pub fn parse_registry_version(channel: InstallChannel, body: &[u8]) -> Result<String, String> {
    match channel {
        InstallChannel::Npx => parse_npm_version(body),
        InstallChannel::Uvx => parse_pypi_version(body),
        InstallChannel::Direct | InstallChannel::Local => parse_github_release_version(body),
    }
}
