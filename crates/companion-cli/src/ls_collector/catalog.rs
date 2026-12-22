use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use companion_core::{
    MAX_MODEL_ID_LEN, OPENCODE_GO_MODEL_PREFIX, ProviderId, RoutedModel, StaticPlaceholderMapping,
    UpstreamModelCatalog, canonicalize_model_id, lookup_static_placeholder,
    normalize_placeholder_enum_key, parse_routing_slug, placeholder_numeric_alias,
    sanitize_model_display_name, sanitize_model_id,
};
use companion_providers::{LsGeneratorMetadata, LsModelConfig, LsModelUsage, LsStepMetadata};
use companion_proxy::bridge::SidecarRoModelEntry;

#[derive(Debug, Clone, Default)]
pub struct CatalogEntry {
    pub model_id: Option<String>,
    pub label: Option<String>,
    pub provider: Option<String>,
    pub model_url: Option<String>,
}

pub(super) fn is_unresolved_placeholder_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty()
        || trimmed.starts_with("MODEL_PLACEHOLDER_")
        || trimmed.bytes().all(|b| b.is_ascii_digit())
}

fn insert_catalog_entry_with_aliases(
    map: &mut HashMap<String, CatalogEntry>,
    raw_key: &str,
    entry: CatalogEntry,
    overwrite: bool,
) {
    let trimmed = raw_key.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut keys = vec![trimmed.to_string()];
    if let Some(enum_key) = normalize_placeholder_enum_key(trimmed) {
        if enum_key != trimmed {
            keys.push(enum_key.clone());
        }
        if let Some(num_key) = placeholder_numeric_alias(&enum_key)
            && num_key != trimmed
        {
            keys.push(num_key);
        }
    }
    for k in keys {
        if overwrite {
            let merged = match map.get(&k) {
                Some(existing) => merge_catalog_entry(Some(entry.clone()), existing),
                None => entry.clone(),
            };
            map.insert(k, merged);
        } else {
            map.entry(k).or_insert_with(|| entry.clone());
        }
    }
}

fn lookup_map_with_aliases<'a>(
    map: &'a HashMap<String, CatalogEntry>,
    raw_key: &str,
) -> Option<&'a CatalogEntry> {
    let trimmed = raw_key.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(hit) = map.get(trimmed) {
        return Some(hit);
    }
    if let Some(enum_key) = normalize_placeholder_enum_key(trimmed) {
        if let Some(hit) = map.get(&enum_key) {
            return Some(hit);
        }
        if let Some(num_key) = placeholder_numeric_alias(&enum_key)
            && let Some(hit) = map.get(&num_key)
        {
            return Some(hit);
        }
    }
    None
}

fn merge_catalog_entry(base: Option<CatalogEntry>, fallback: &CatalogEntry) -> CatalogEntry {
    match base {
        None => fallback.clone(),
        Some(mut acc) => {
            let acc_has_real_id = acc
                .model_id
                .as_deref()
                .is_some_and(|s| !is_unresolved_placeholder_id(s));
            if !acc_has_real_id
                && let Some(ref fb_id) = fallback.model_id
                && !is_unresolved_placeholder_id(fb_id)
            {
                acc.model_id = Some(fb_id.clone());
            } else if acc.model_id.is_none() {
                acc.model_id = fallback.model_id.clone();
            }
            if acc.label.as_deref().is_none_or(|s| s.trim().is_empty()) {
                acc.label = fallback.label.clone();
            }
            if acc.provider.as_deref().is_none_or(|s| s.trim().is_empty()) {
                acc.provider = fallback.provider.clone();
            }
            if acc.model_url.as_deref().is_none_or(|s| s.trim().is_empty()) {
                acc.model_url = fallback.model_url.clone();
            }
            acc
        }
    }
}

pub(super) fn current_epoch_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

fn non_empty_trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn ls_model_config_to_ro_entry(cfg: &LsModelConfig) -> Option<SidecarRoModelEntry> {
    let label = non_empty_trimmed(cfg.label.as_deref())?;
    let model_id = non_empty_trimmed(cfg.model_id.as_deref()).or_else(|| {
        cfg.model_or_alias
            .as_ref()
            .and_then(|moa| non_empty_trimmed(moa.model.as_deref()))
    });
    let alias = cfg
        .model_or_alias
        .as_ref()
        .and_then(|moa| non_empty_trimmed(moa.alias.as_deref()));
    let model_url = non_empty_trimmed(cfg.model_url.as_deref());
    let provider_enum = non_empty_trimmed(cfg.provider.as_deref());
    let quota_remaining_fraction = cfg.effective_quota_fraction();
    let quota_resets_at_utc = quota_remaining_fraction.and_then(|_| {
        cfg.quota_info
            .as_ref()
            .and_then(|qi| qi.reset_time_ms())
            .map(|ms| ms / 1_000)
    });
    Some(SidecarRoModelEntry {
        label,
        model_id,
        alias,
        model_url,
        provider_enum,
        in_client_configs: cfg.in_client_configs,
        disabled: cfg.disabled,
        quota_remaining_fraction,
        quota_resets_at_utc,
    })
}

#[derive(Debug, Default)]
pub struct ModelCatalog {
    entries: HashMap<String, CatalogEntry>,
    upstream_entries: HashMap<String, CatalogEntry>,
    learned_entries: HashMap<String, CatalogEntry>,
    latest_ls_models: Vec<SidecarRoModelEntry>,
    models_fetched_at_ms: Option<u64>,
    upstream_catalog: Option<Arc<UpstreamModelCatalog>>,
    upstream_version: u64,
    last_refreshed: Option<Instant>,
}

impl ModelCatalog {
    pub fn with_upstream_catalog(upstream_catalog: Option<Arc<UpstreamModelCatalog>>) -> Self {
        let mut catalog = Self {
            upstream_catalog,
            ..Default::default()
        };
        catalog.sync_from_upstream();
        catalog
    }

    pub fn sync_from_upstream(&mut self) {
        let Some(ref uc) = self.upstream_catalog else {
            return;
        };
        let ver = uc.version();
        if ver == self.upstream_version {
            return;
        }
        let snap = uc.snapshot();
        let mut next = HashMap::with_capacity(snap.len() * 2);
        for (key, item) in snap {
            let entry = CatalogEntry {
                model_id: item.model_id,
                label: item.display_name,
                provider: item.model_provider.or(item.api_provider),
                model_url: item.model_url,
            };
            insert_catalog_entry_with_aliases(&mut next, &key, entry, true);
        }
        self.upstream_entries = next;
        self.upstream_version = ver;
    }

    pub fn update(&mut self, configs: Vec<LsModelConfig>, now: Instant) {
        self.update_at_epoch_ms(configs, now, current_epoch_ms());
    }

    pub(crate) fn update_at_epoch_ms(
        &mut self,
        configs: Vec<LsModelConfig>,
        now: Instant,
        epoch_ms: u64,
    ) {
        self.latest_ls_models = configs
            .iter()
            .filter_map(ls_model_config_to_ro_entry)
            .collect();
        self.models_fetched_at_ms = Some(epoch_ms);

        // Merge/upsert into self.entries (preserving previously seen session models even if
        // removed from a subsequent GetCascadeModelConfigData response).
        // Iterate in reverse so earlier configs (clientModelConfigs) take precedence over
        // later configs (cached/battleMode) within the same refresh batch.
        for cfg in configs.into_iter().rev() {
            let entry = CatalogEntry {
                model_id: cfg.model_id,
                label: cfg.label,
                provider: cfg.provider,
                model_url: cfg.model_url,
            };
            if let Some(moa) = cfg.model_or_alias {
                if let Some(model) = moa.model
                    && !model.trim().is_empty()
                {
                    insert_catalog_entry_with_aliases(
                        &mut self.entries,
                        &model,
                        entry.clone(),
                        true,
                    );
                }
                if let Some(alias) = moa.alias
                    && !alias.trim().is_empty()
                {
                    insert_catalog_entry_with_aliases(&mut self.entries, &alias, entry, false);
                }
            }
        }
        self.last_refreshed = Some(now);
    }

    pub fn learn_from_generator_metadata(&mut self, metadata: &[LsGeneratorMetadata]) -> bool {
        let mut learned_any = false;
        for item in metadata {
            let Some(ref chat_model) = item.chat_model else {
                continue;
            };
            let Some(raw_enum) = chat_model
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let response_model = chat_model
                .response_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let display_name = chat_model
                .model_display_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if response_model.is_none() && display_name.is_none() {
                continue;
            }
            let entry = CatalogEntry {
                model_id: response_model,
                label: display_name,
                provider: None,
                model_url: None,
            };
            insert_catalog_entry_with_aliases(&mut self.learned_entries, raw_enum, entry, true);
            learned_any = true;
        }
        learned_any
    }

    pub fn lookup(&self, key: &str) -> Option<&CatalogEntry> {
        lookup_map_with_aliases(&self.entries, key)
            .or_else(|| lookup_map_with_aliases(&self.upstream_entries, key))
            .or_else(|| lookup_map_with_aliases(&self.learned_entries, key))
    }

    pub fn lookup_merged(&self, key: &str) -> Option<CatalogEntry> {
        let mut acc: Option<CatalogEntry> = None;
        if let Some(e) = lookup_map_with_aliases(&self.entries, key) {
            acc = Some(merge_catalog_entry(acc, e));
        }
        if let Some(e) = lookup_map_with_aliases(&self.upstream_entries, key) {
            acc = Some(merge_catalog_entry(acc, e));
        }
        if let Some(e) = lookup_map_with_aliases(&self.learned_entries, key) {
            acc = Some(merge_catalog_entry(acc, e));
        }
        acc
    }

    pub fn has_resolved_entry(&self, key: &str) -> bool {
        self.lookup_merged(key).is_some_and(|entry| {
            entry
                .model_id
                .as_deref()
                .is_some_and(|id| !is_unresolved_placeholder_id(id))
                || entry
                    .model_url
                    .as_deref()
                    .and_then(|u| u.strip_prefix("gemini-api://"))
                    .is_some_and(|s| !s.trim().is_empty())
        })
    }

    pub fn has_loaded(&self) -> bool {
        self.last_refreshed.is_some()
    }

    pub fn latest_ls_models(&self) -> &[SidecarRoModelEntry] {
        &self.latest_ls_models
    }

    pub fn models_fetched_at_ms(&self) -> Option<u64> {
        self.models_fetched_at_ms
    }

    pub fn models_snapshot_is_fresh(&self, ttl: Duration, now_ms: u64) -> bool {
        let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
        self.models_fetched_at_ms
            .is_some_and(|at_ms| now_ms >= at_ms && (now_ms - at_ms) < ttl_ms)
    }

    pub fn can_refresh(&self, min_interval: Duration, now: Instant) -> bool {
        self.last_refreshed
            .is_none_or(|last| now.saturating_duration_since(last) >= min_interval)
    }

    pub fn needs_refresh_for_enum(
        &self,
        model_enum: Option<&str>,
        min_interval: Duration,
        now: Instant,
    ) -> bool {
        let Some(key) = model_enum else {
            return false;
        };
        if !is_unresolved_placeholder_id(key) {
            return false;
        }
        !self.has_resolved_entry(key) && self.can_refresh(min_interval, now)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributedModel {
    pub provider: String,
    pub source: String,
    pub model: String,
    pub model_display_name: Option<String>,
    pub variant_key: String,
}

fn sanitize_display_as_stats_model(raw: &str) -> Option<String> {
    let cleaned: String = sanitize_model_display_name(raw)?
        .chars()
        .filter(|c| *c != '"' && *c != '\\')
        .take(MAX_MODEL_ID_LEN)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn non_placeholder_canonical(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if is_unresolved_placeholder_id(trimmed) {
        return None;
    }
    let canon = canonicalize_model_id(trimmed);
    if canon == "unknown" || is_unresolved_placeholder_id(&canon) {
        None
    } else {
        Some(canon)
    }
}

fn strip_routing_wrapper_prefixes(raw: &str) -> &str {
    let mut stripped = raw.trim();
    loop {
        let lower = stripped.to_ascii_lowercase();
        if lower.starts_with("gemini-api://") {
            stripped = stripped["gemini-api://".len()..].trim_start_matches('/');
            continue;
        }
        if lower.starts_with("companion/") {
            stripped = stripped["companion/".len()..].trim_start_matches('/');
            continue;
        }
        if lower.starts_with("models/") {
            stripped = stripped["models/".len()..].trim_start_matches('/');
            continue;
        }
        break;
    }
    stripped
}

fn parse_explicit_canonical_slug(raw: &str) -> Option<RoutedModel> {
    let stripped = strip_routing_wrapper_prefixes(raw);
    let (prefix, _) = stripped.split_once("--")?;
    ProviderId::from_wire_prefix(prefix)?;
    parse_routing_slug(stripped).ok()
}

fn is_openrouter_identifier(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let stripped = strip_routing_wrapper_prefixes(trimmed);
    if companion_core::is_openrouter_proxy_slug(stripped) {
        return true;
    }
    if let Some(rest) = stripped.strip_prefix(companion_core::OPENROUTER_PROXY_SLUG_PREFIX)
        && !rest.is_empty()
    {
        let companion_canon = canonicalize_model_id(&format!("companion/{stripped}"));
        if companion_core::validate_openrouter_config_model_id(&companion_canon).is_ok()
            || companion_core::validate_openrouter_config_model_id(rest).is_ok()
        {
            return true;
        }
    }
    let bare = canonicalize_model_id(trimmed);
    companion_core::is_openrouter_proxy_slug(&bare)
        || (bare.contains('/') && companion_core::validate_openrouter_model_id(&bare).is_ok())
}

fn is_openrouter_model_candidate(
    raw_model_url: Option<&str>,
    raw_model_id: Option<&str>,
    display_name: Option<&str>,
) -> bool {
    if raw_model_url.is_some_and(is_openrouter_identifier)
        || raw_model_id.is_some_and(is_openrouter_identifier)
    {
        return true;
    }
    display_name.is_some_and(|d| d.to_ascii_lowercase().contains("(openrouter)"))
}

fn is_opencode_go_identifier(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let stripped = strip_routing_wrapper_prefixes(trimmed);
    parse_routing_slug(stripped)
        .is_ok_and(|routed| routed.target.provider == ProviderId::OpenCodeGo)
        || companion_core::is_opencode_go_model(stripped)
        || companion_core::is_opencode_go_model(&canonicalize_model_id(trimmed))
}

fn is_opencode_go_model_candidate(
    raw_model_url: Option<&str>,
    raw_model_id: Option<&str>,
    display_name: Option<&str>,
) -> bool {
    if raw_model_url.is_some_and(is_opencode_go_identifier)
        || raw_model_id.is_some_and(is_opencode_go_identifier)
    {
        return true;
    }
    display_name.is_some_and(|d| d.to_ascii_lowercase().contains("(opencode go)"))
}

fn is_ollama_model_candidate(raw_model_id: Option<&str>, display_name: Option<&str>) -> bool {
    if let Some(mid) = raw_model_id {
        let bare = canonicalize_model_id(mid);
        if companion_core::is_ollama_model(&bare) {
            return true;
        }
    }
    display_name.is_some_and(|d| d.to_ascii_lowercase().contains("(ollama)"))
}

fn is_codex_model_candidate(raw_model_id: Option<&str>, display_name: Option<&str>) -> bool {
    if let Some(mid) = raw_model_id {
        let bare = canonicalize_model_id(mid);
        if companion_core::is_codex_model(&bare) {
            return true;
        }
        let lower = bare.to_ascii_lowercase();
        if (lower.starts_with("gpt-") && !lower.starts_with("gpt-oss"))
            || lower.starts_with("codex-")
        {
            return true;
        }
    }
    display_name.is_some_and(|d| d.to_ascii_lowercase().contains("(codex)"))
}

fn is_internal_byom_enum(model_enum: Option<&str>) -> bool {
    matches!(
        model_enum,
        Some("MODEL_GOOGLE_GEMINI_INTERNAL_BYOM" | "326")
    )
}

/// Legacy-only heuristic provider fallback for pre-PR4 non-canonical `modelUrl` / `companion/*`
/// entries when `parse_routing_slug()` could not resolve `ProviderId` structurally from `modelUrl`.
fn legacy_proxy_provider_from_candidates(
    raw_model_url: Option<&str>,
    raw_model_id: Option<&str>,
    catalog_model_id: Option<&str>,
    display_name: Option<&str>,
) -> &'static str {
    if is_openrouter_model_candidate(raw_model_url, raw_model_id, display_name)
        || catalog_model_id.is_some_and(|id| is_openrouter_model_candidate(None, Some(id), None))
    {
        "openrouter"
    } else if is_opencode_go_model_candidate(raw_model_url, raw_model_id, display_name)
        || catalog_model_id.is_some_and(|id| is_opencode_go_model_candidate(None, Some(id), None))
    {
        "opencode-go"
    } else if is_ollama_model_candidate(raw_model_id, display_name) {
        "ollama"
    } else if is_codex_model_candidate(raw_model_id, display_name) {
        "openai-codex"
    } else {
        "gemini"
    }
}

#[allow(clippy::too_many_arguments)]
fn map_provider_from_api_provider(
    api_provider: Option<&str>,
    source: &str,
    model_enum: Option<&str>,
    raw_model_url: Option<&str>,
    raw_model_id: Option<&str>,
    unstripped_model_id: Option<&str>,
    display_name: Option<&str>,
    static_entry: Option<StaticPlaceholderMapping>,
) -> String {
    if let Some(ap) = api_provider {
        match ap {
            "API_PROVIDER_ANTHROPIC_VERTEX"
            | "26"
            | "API_PROVIDER_OPENAI_VERTEX"
            | "31"
            | "API_PROVIDER_OPENAI_RESPONSES_VERTEX"
            | "32" => return "antigravity".to_string(),
            "API_PROVIDER_GOOGLE_GEMINI" | "24" => {
                return if source != "builtin" {
                    legacy_proxy_provider_from_candidates(
                        raw_model_url,
                        raw_model_id,
                        unstripped_model_id,
                        display_name,
                    )
                    .to_string()
                } else {
                    "antigravity".to_string()
                };
            }
            "API_PROVIDER_GOOGLE_VERTEX"
            | "3"
            | "API_PROVIDER_GOOGLE_EVERGREEN"
            | "30"
            | "API_PROVIDER_INTERNAL"
            | "1" => {
                return if source == "proxy" && is_internal_byom_enum(model_enum) {
                    legacy_proxy_provider_from_candidates(
                        raw_model_url,
                        raw_model_id,
                        unstripped_model_id,
                        display_name,
                    )
                    .to_string()
                } else {
                    "antigravity".to_string()
                };
            }
            _ => {}
        }
    }

    if source == "proxy" || source == "direct" {
        if source == "proxy" {
            return legacy_proxy_provider_from_candidates(
                raw_model_url,
                raw_model_id,
                unstripped_model_id,
                display_name,
            )
            .to_string();
        }
        return "gemini".to_string();
    }

    if let Some(mapped) = static_entry {
        return mapped.provider.to_string();
    }

    "antigravity".to_string()
}

fn model_from_routed(routed: &RoutedModel) -> Option<String> {
    match routed.target.provider {
        ProviderId::Gemini => non_placeholder_canonical(&routed.target.upstream_model),
        _ => {
            let trimmed = routed.target.upstream_model.trim();
            if is_unresolved_placeholder_id(trimmed) {
                None
            } else {
                Some(
                    companion_core::resolve_upstream_model(
                        routed.target.provider,
                        &routed.target.upstream_model,
                    )
                    .into_owned(),
                )
            }
        }
    }
}

/// Deterministic 3-tier attribution (`GetCascadeModelConfigData` / `fetchAvailableModels` /
/// `GeneratorMetadata` + `responseHeader` 3-way wire fingerprint + `apiProvider`/`modelInfo` +
/// static placeholder fallback).
pub fn resolve_attribution(
    meta: &LsStepMetadata,
    usage: &LsModelUsage,
    catalog: &ModelCatalog,
) -> AttributedModel {
    let model_enum = meta.generator_model.as_deref().or(usage.model.as_deref());
    let catalog_entry = model_enum.and_then(|key| catalog.lookup_merged(key));
    let static_entry = model_enum.and_then(lookup_static_placeholder);

    let resp_hdr = usage.response_header.as_ref();
    let has_builtin_session = resp_hdr.is_some_and(|h| h.has_builtin_session_id());
    let has_direct_session = resp_hdr.is_some_and(|h| h.has_direct_session_id());
    let has_hdr_response_id = resp_hdr.is_some_and(|h| h.has_response_id());

    let catalog_model_id = catalog_entry
        .as_ref()
        .and_then(|c| c.model_id.as_deref())
        .filter(|s| !s.trim().is_empty());
    let catalog_model_url = catalog_entry
        .as_ref()
        .and_then(|c| c.model_url.as_deref())
        .filter(|s| !s.trim().is_empty());
    let info_model_url = meta
        .model_info
        .as_ref()
        .and_then(|i| i.model_url.as_deref())
        .filter(|s| !s.trim().is_empty());
    let info_model_id = meta
        .model_info
        .as_ref()
        .and_then(|i| i.model_id.as_deref())
        .filter(|s| !s.trim().is_empty());

    let is_companion_catalog = catalog_model_id.is_some_and(|id| id.starts_with("companion/"))
        || (catalog_model_url.is_some_and(|u| u.starts_with("gemini-api://"))
            && !has_builtin_session
            && !has_direct_session);

    let source = if is_companion_catalog {
        "proxy".to_string()
    } else if has_builtin_session {
        "builtin".to_string()
    } else if has_hdr_response_id && !has_direct_session {
        "proxy".to_string()
    } else if has_hdr_response_id && has_direct_session {
        "direct".to_string()
    } else if info_model_url.is_some_and(|u| u.starts_with("gemini-api://")) {
        "proxy".to_string()
    } else {
        "builtin".to_string()
    };

    let raw_model_url = catalog_model_url.or(info_model_url);
    let routed_slug_source = catalog_model_url
        .filter(|u| u.starts_with("gemini-api://"))
        .or_else(|| info_model_url.filter(|u| u.starts_with("gemini-api://")));
    let routed_from_url = routed_slug_source
        .and_then(|u| u.strip_prefix("gemini-api://"))
        .and_then(|slug| parse_routing_slug(slug).ok());
    let routed_from_id = if routed_from_url.is_none() {
        catalog_model_id
            .and_then(parse_explicit_canonical_slug)
            .or_else(|| info_model_id.and_then(parse_explicit_canonical_slug))
    } else {
        None
    };
    let routed_canonical = routed_from_url.as_ref().or(routed_from_id.as_ref());

    let dynamic_model = if is_companion_catalog {
        if catalog_model_url.is_some_and(|u| u.starts_with("gemini-api://")) {
            routed_from_url
                .as_ref()
                .and_then(model_from_routed)
                .or_else(|| {
                    catalog_model_url
                        .and_then(|u| u.strip_prefix("gemini-api://"))
                        .and_then(non_placeholder_canonical)
                })
        } else {
            None
        }
        .or_else(|| catalog_model_id.and_then(non_placeholder_canonical))
    } else {
        catalog_model_id
            .and_then(non_placeholder_canonical)
            .or_else(|| {
                if catalog_model_url.is_some_and(|u| u.starts_with("gemini-api://")) {
                    routed_from_url.as_ref().and_then(model_from_routed)
                } else {
                    None
                }
            })
    }
    .or_else(|| {
        meta.model_info.as_ref().and_then(|info| {
            info.model_url
                .as_deref()
                .and_then(|u| u.strip_prefix("gemini-api://"))
                .and_then(|slug| {
                    routed_from_url
                        .as_ref()
                        .filter(|_| {
                            catalog_model_url.is_none_or(|cu| !cu.starts_with("gemini-api://"))
                        })
                        .and_then(model_from_routed)
                        .or_else(|| non_placeholder_canonical(slug))
                })
                .or_else(|| {
                    info.vertex_model_id
                        .as_deref()
                        .and_then(non_placeholder_canonical)
                })
                .or_else(|| {
                    info.model_name
                        .as_deref()
                        .and_then(non_placeholder_canonical)
                })
                .or_else(|| info.model_id.as_deref().and_then(non_placeholder_canonical))
        })
    });

    let used_static_model = dynamic_model.is_none() && static_entry.is_some();

    let model_display_name = catalog_entry
        .as_ref()
        .and_then(|c| c.label.as_deref())
        .or_else(|| {
            meta.model_info
                .as_ref()
                .and_then(|i| i.display_name.as_deref())
        })
        .and_then(sanitize_model_display_name)
        .or_else(|| {
            if used_static_model {
                static_entry.map(|s| s.display_name.to_string())
            } else {
                None
            }
        });

    let mut model = dynamic_model
        .or_else(|| static_entry.map(|s| s.model_id.to_string()))
        .or_else(|| {
            model_display_name
                .as_deref()
                .and_then(sanitize_display_as_stats_model)
        })
        .unwrap_or_else(|| sanitize_model_id(model_enum.unwrap_or("unknown")));

    let api_provider = usage.api_provider.as_deref().or_else(|| {
        meta.model_info
            .as_ref()
            .and_then(|i| i.api_provider.as_deref())
    });

    // Canonical `<provider_code>--<escaped>` routing slugs resolve `ProviderId` structurally
    // without family guessing; legacy-only `is_*_model_candidate` heuristics handle pre-PR4
    // non-canonical `modelUrl` / `companion/*` entries.
    let provider = if let Some(routed) = routed_canonical
        && source == "proxy"
    {
        routed.target.provider.db_provider().to_string()
    } else if is_companion_catalog {
        let candidate = legacy_proxy_provider_from_candidates(
            raw_model_url,
            Some(&model),
            catalog_model_id.or(info_model_id),
            model_display_name.as_deref(),
        );
        if candidate != "gemini" {
            candidate.to_string()
        } else if companion_core::is_supported_gemini_model(&model)
            || model.to_ascii_lowercase().starts_with("gemini-")
        {
            "gemini".to_string()
        } else {
            map_provider_from_api_provider(
                api_provider,
                &source,
                model_enum,
                raw_model_url,
                Some(&model),
                info_model_id.or(catalog_model_id),
                model_display_name.as_deref(),
                static_entry,
            )
        }
    } else {
        map_provider_from_api_provider(
            api_provider,
            &source,
            model_enum,
            raw_model_url,
            Some(&model),
            info_model_id.or(catalog_model_id),
            model_display_name.as_deref(),
            static_entry,
        )
    };

    if routed_canonical.is_none()
        && provider == "opencode-go"
        && let Some(stripped) = model.strip_prefix(OPENCODE_GO_MODEL_PREFIX)
        && !stripped.is_empty()
    {
        model = stripped.to_string();
    }

    if source == "proxy" {
        if provider == "openrouter"
            && model.starts_with(companion_core::OPENROUTER_PROXY_SLUG_PREFIX)
        {
            let unwrapped = canonicalize_model_id(&format!("companion/{model}"));
            if companion_core::validate_openrouter_config_model_id(&unwrapped).is_ok() {
                model = unwrapped;
            }
        }
        if let Some(provider_id) = ProviderId::from_db_provider(&provider) {
            model = companion_core::resolve_upstream_model(provider_id, &model).into_owned();
        }
    }

    let variant_key = model_enum
        .filter(|s| !s.trim().is_empty())
        .or_else(|| catalog_model_id.filter(|s| !s.trim().is_empty()))
        .map(sanitize_model_id)
        .unwrap_or_else(|| model.clone());

    AttributedModel {
        provider,
        source,
        model,
        model_display_name,
        variant_key,
    }
}

pub(super) fn generator_metadata_model_enum(entry: &LsGeneratorMetadata) -> Option<&str> {
    let chat = entry.chat_model.as_ref()?;
    chat.model
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            chat.usage
                .as_ref()
                .and_then(|u| u.model.as_deref())
                .filter(|s| !s.trim().is_empty())
        })
}

pub(super) fn resolve_generator_metadata_model(
    entry: &LsGeneratorMetadata,
    catalog: &ModelCatalog,
) -> Option<(String, String)> {
    let chat = entry.chat_model.as_ref()?;
    let chat_model = chat.model.as_deref().filter(|s| !s.trim().is_empty());
    let usage_model = chat
        .usage
        .as_ref()
        .and_then(|u| u.model.as_deref())
        .filter(|s| !s.trim().is_empty());
    let response_model = chat
        .response_model
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    if chat_model.is_none() && usage_model.is_none() && response_model.is_none() {
        return None;
    }
    let generator_model = chat_model
        .or_else(|| {
            if usage_model.is_none() {
                response_model
            } else {
                None
            }
        })
        .map(str::to_string);
    let meta = LsStepMetadata {
        generator_model,
        ..Default::default()
    };
    let default_usage = LsModelUsage::default();
    let usage = chat.usage.as_ref().unwrap_or(&default_usage);
    let attr = resolve_attribution(&meta, usage, catalog);
    if attr.model == "unknown" {
        None
    } else {
        Some((attr.provider, attr.model))
    }
}
