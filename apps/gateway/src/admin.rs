//! The web UI under `/ui/`, and the admin API it reads under `/ui/api/`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::middleware::from_fn_with_state;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use respan_gateway_core::futures::{Stream, StreamExt, stream};
use respan_gateway_http::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use respan_gateway_http::http::{HeaderValue, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::app::{Process, ReloadError};
use crate::auth::{self, ClientKeys};
use crate::compose::Plan;
use crate::config::{Config, ModelFilterConfig, Source};
use crate::formats::{KnownFormat, first_of_each_kind};
use crate::history::{CSV_HEADER, Filter, csv_row};
use crate::mcp::Transport;
use crate::requests::{RequestRecord, rfc3339};
use respan_gateway_core::Gateway;
use respan_gateway_plugin_routing::{Ask, By, Routes};
use respan_gateway_plugin_tool_loop::ToolFilter;

mod config;
mod config_edit;

mod assets {
    include!(concat!(env!("OUT_DIR"), "/ui_assets.rs"));
}

/// What the admin API reports, of one build of the config; what outlives a
/// reload is in its [`Process`].
pub struct Admin {
    process: Arc<Process>,
    source: Source,
    /// The config as the admin API shows it when there is no file.
    stand_in: serde_json::Value,
    auth_required: bool,
    /// Each provider, as `/ui/api/providers` lists it (`name`, `vendor`
    /// (string or null), `formats`, `kinds`, `base_url` (string),
    /// `credentials` (`"gateway"` or `"client"`), `enabled`, and the
    /// counts), but its counts.
    providers: Vec<Value>,
    /// The formats served, as `/ui/api/routes` lists them.
    serve: Vec<Value>,
    /// The router, read live for its record of each candidate.
    routes: Arc<Routes>,
    /// A format served of each kind, for the explain endpoint.
    kinds: Vec<(&'static str, String)>,
    /// Each MCP server, as `/ui/api/mcp` lists it but its counts and status.
    mcp: Vec<Value>,
    /// The tool loop's and the aggregate's servers, and which of their
    /// tools each offers.
    tool_loop: Option<(Vec<String>, ToolFilter)>,
    aggregate: Option<(Vec<String>, ToolFilter)>,
    /// The gateway, which the tools of a server are asked through.
    gateway: Gateway,
    /// Each provider's models, asked now when the UI lists one; shares the
    /// serving gateway's catalog, so what the UI shows is what it exposes.
    models: Arc<crate::models::Models>,
    /// Each provider's `models.include`/`exclude` globs, for the UI to show
    /// and pass through what it does not edit.
    model_filters: HashMap<String, ModelFilterConfig>,
    /// The configuration file's edits, one at a time.
    edit_lock: parking_lot::Mutex<()>,
    /// Each server's tools as last asked, for a minute.
    /// Each MCP server's tools as last listed, for a minute.
    tools: moka::sync::Cache<String, Value>,
    /// How sending traces to Respan goes, if its plugin is on.
    respan: Option<Arc<respan_gateway_plugin_respan::Health>>,
}

impl Admin {
    /// Where the config comes from (`file`, `environment`, `proxy` or
    /// `inline`) and, for a file, its path as given.
    fn source_and_path(&self) -> (&'static str, Option<String>) {
        match &self.source {
            Source::File(path) => ("file", Some(path.display().to_string())),
            Source::Environment => ("environment", None),
            Source::Proxy => ("proxy", None),
            Source::Inline => ("inline", None),
        }
    }

    pub(crate) fn new(
        process: Arc<Process>,
        config: &Config,
        plan: &Plan,
        formats: &[KnownFormat],
        gateway: Gateway,
        aggregate: Option<Vec<String>>,
    ) -> Self {
        let providers = plan
            .upstreams
            .iter()
            .map(|u| {
                let formats: Vec<&str> = u.entries.iter().map(|e| e.format.as_str()).collect();
                let kinds = first_of_each_kind(u.entries.iter().map(|e| (e.kind, ())));
                let kinds: Vec<&str> = kinds.iter().map(|(kind, _)| *kind).collect();
                json!({
                    "name": u.name,
                    "vendor": Some(u.provider.vendor().id).filter(|id| !id.is_empty()),
                    "formats": formats,
                    "kinds": kinds,
                    "base_url": u.entries.first().map_or(String::new(), |e| crate::redact::url(&e.base_url)),
                    "credentials": if u.own_key { "gateway" } else { "client" },
                    "enabled": u.enabled,
                })
            })
            .collect();
        let serve: Vec<Value> = plan
            .serve
            .iter()
            .filter_map(|name| formats.iter().find(|f| f.name == *name))
            .map(|f| json!({ "format": f.name, "kind": f.kind, "endpoints": f.endpoints }))
            .collect();
        let mcp = plan
            .mcp
            .iter()
            .map(|s| {
                let credentials = match (&s.transport, s.own_key, s.forward_auth) {
                    (Transport::Stdio { .. }, ..) => "none",
                    (_, true, _) => "gateway",
                    (_, false, true) => "client",
                    (_, false, false) => "none",
                };
                json!({
                    "name": s.name,
                    "transport": s.transport_label(),
                    "target": s.target(),
                    "endpoint": s.endpoint(),
                    "credentials": credentials,
                    "auth": s.key_from,
                })
            })
            .collect();
        let served = plan.serve.iter();
        let served = served.filter_map(|name| formats.iter().find(|f| f.name == *name));
        let kinds = first_of_each_kind(served.map(|f| (f.kind, f.name.clone())));
        Self {
            process,
            source: config.source.clone(),
            stand_in: config::stand_in(config),
            auth_required: !plan.keys.is_empty(),
            providers,
            serve,
            routes: plan.routes.clone(),
            kinds,
            mcp,
            tool_loop: (config.plugins.tool_loop.as_ref()).map(|t| {
                let filter = ToolFilter::new(t.allow.clone(), t.deny.clone());
                (crate::tool_loop::servers(t, &plan.mcp), filter)
            }),
            aggregate: aggregate.map(|servers| (servers, ToolFilter::default())),
            gateway,
            models: Arc::new(crate::models::Models::new(
                &plan.upstreams,
                plan.routes.clone(),
            )),
            model_filters: config
                .providers
                .iter()
                .filter_map(|(name, p)| Some((name.to_owned(), p.models.clone()?)))
                .collect(),
            edit_lock: parking_lot::Mutex::new(()),
            tools: moka::sync::Cache::builder()
                .time_to_live(Duration::from_secs(60))
                .build(),
            respan: None,
        }
    }

    /// With `health`, the Respan plugin's, to show.
    pub(crate) fn respan(
        mut self,
        health: Option<Arc<respan_gateway_plugin_respan::Health>>,
    ) -> Self {
        self.respan = health;
        self
    }

    /// Whether provider `name` is switched on; a name it does not know is
    /// not.
    fn provider_on(&self, name: &str) -> bool {
        self.providers
            .iter()
            .find(|p| p["name"] == name)
            .is_some_and(|p| p["enabled"] == true)
    }
}

/// `/` to the UI, the UI's files, and the admin API behind `keys`.
pub fn router(admin: Arc<Admin>, keys: Arc<ClientKeys>) -> Router {
    let api = Router::new()
        .route("/ui/api/overview", get(overview))
        .route("/ui/api/providers", get(providers))
        .route("/ui/api/providers/series", get(provider_series))
        .route(
            "/ui/api/providers/{name}",
            get(not_found).put(switch_provider),
        )
        .route("/ui/api/statistics", get(statistics))
        .route(
            "/ui/api/providers/{name}/models",
            get(provider_models).put(save_provider_models),
        )
        .route("/ui/api/mcp", get(mcp))
        .route("/ui/api/mcp/{name}", get(not_found).put(switch_server))
        .route("/ui/api/mcp/{name}/tools", get(mcp_tools))
        .route(
            "/ui/api/mcp/{name}/tools/{tool}",
            get(not_found).put(switch_tool),
        )
        .route("/ui/api/routes", get(routes))
        .route("/ui/api/routes/explain", get(explain))
        .route("/ui/api/requests", get(requests))
        .route("/ui/api/requests/export", get(export))
        .route("/ui/api/requests/{id}", get(request))
        .route("/ui/api/clients", get(clients))
        .route("/ui/api/events", get(events))
        .route("/ui/api/reload", post(reload))
        .route("/ui/api/config", get(config::show))
        .route("/ui/api/{*rest}", get(not_found))
        .route_layer(from_fn_with_state(keys, auth::require_admin))
        .with_state(admin);
    Router::new()
        .route("/", get(|| async { Redirect::to("/ui/") }))
        .route("/ui", get(|| async { Redirect::to("/ui/") }))
        .route("/ui/", get(|| async { asset("index.html") }))
        .route(
            "/ui/{*path}",
            get(|Path(path): Path<String>| async move { asset(&path) }),
        )
        .merge(api)
}

/// `reloaded_at` and `restart_required`, as a reload and a save answer.
fn reloaded_json(
    process: &Process,
    reloaded: &crate::app::Reloaded,
) -> serde_json::Map<String, Value> {
    let at = *process.reloaded_at.lock();
    let Value::Object(map) = json!({
        "reloaded_at": at.map(rfc3339),
        "restart_required": reloaded.restart_required,
    }) else {
        unreachable!("an object literal")
    };
    map
}

/// `POST /ui/api/reload`: reads the config source again and swaps the new
/// gateway in for new requests; requests and sessions open finish on the
/// old one, the request log carries over.
///
/// ```json
/// { "reloaded_at": "2026-10-11T09:30:00Z", "restart_required": [] }
/// ```
///
/// `restart_required` names what only a restart applies, such as a changed
/// `listen`. A config that cannot be read or composed is `422` (error type
/// `invalid_config`, the message saying why) and the previous config keeps
/// serving; a gateway with no config file or environment to read again is
/// `409` (`reload_unavailable`).
async fn reload(State(admin): State<Arc<Admin>>) -> Response {
    let process = admin.process.clone();
    match process.reload() {
        Ok(reloaded) => Json(reloaded_json(&process, &reloaded)).into_response(),
        Err(e @ ReloadError::Unavailable) => {
            auth::error(StatusCode::CONFLICT, "reload_unavailable", &e.to_string())
        }
        Err(e @ ReloadError::Invalid(_)) => auth::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_config",
            &e.to_string(),
        ),
    }
}

/// `GET /ui/api/overview`:
///
/// ```json
/// {
///   "version": "0.1.0",
///   "listen": "127.0.0.1:8080",          // string, or null before the socket is bound
///   "started_at": "2026-10-11T09:00:00Z",
///   "uptime_seconds": 12,
///   "reloaded_at": null,                 // RFC 3339 time of the last config reload, or null if never reloaded
///   "auth_required": false,
///   "config_source": "file",             // "file" | "environment" | "proxy" | "inline"
///   "config_path": "gateway.toml",       // the file as given; null unless config_source is "file"
///   "totals": { ... }
/// }
/// ```
async fn overview(State(admin): State<Arc<Admin>>) -> Json<Value> {
    let (source, path) = admin.source_and_path();
    let process = &admin.process;
    let reloaded_at = *process.reloaded_at.lock();
    Json(json!({
        "version": crate::VERSION,
        "listen": process.listen.get().map(ToString::to_string),
        "started_at": rfc3339(process.started_at),
        "uptime_seconds": process.started.elapsed().as_secs(),
        "reloaded_at": reloaded_at.map(rfc3339),
        "auth_required": admin.auth_required,
        "config_source": source,
        "config_path": path,
        "totals": process.log.totals(),
        "history": process.log.capacity(),
        "respan": admin.respan.as_ref().map(|h| respan_json(&h.report())),
    }))
}

/// How sending traces to Respan goes: spans `sent`, `rejected` and
/// `failed`, traces `dropped`, the last success (`ok_at`) and `error`, and
/// whether it is `failing` now.
fn respan_json(report: &respan_gateway_plugin_respan::Report) -> Value {
    let error = report.error.as_ref();
    json!({
        "sent": report.sent,
        "rejected": report.rejected,
        "failed": report.failed,
        "dropped": report.dropped,
        "ok_at": report.ok_at.map(rfc3339),
        "error": error.map(|(at, why)| json!({ "at": rfc3339(*at), "message": why })),
        "failing": report.failing,
    })
}

/// `GET /ui/api/providers`: each provider as configured, with what it has
/// served since the gateway started and what its kept requests say over the
/// metrics window: the last five minutes, or less when the kept requests do
/// not reach back that far (`window.seconds`, `window.capped`), and
/// `enabled`: whether it is switched on ([`switch_provider`]).
///
/// ```json
/// {
///   "window": { "seconds": 300.0, "capped": false },
///   "providers": [{
///     "name": "openai", "vendor": "openai",
///     "formats": ["openai-chat"], "kinds": ["chat"],
///     "base_url": "https://api.openai.com/v1",
///     "credentials": "gateway", "enabled": true,
///     "requests": 120, "errors": 1, "avg_latency_ms": 812,
///     "input_tokens": 40000, "output_tokens": 3000,
///     "window": {
///       "requests": 12, "errors": 0,
///       "input_tokens": 4000, "output_tokens": 300,
///       "ttft_ms": 230, "tpot_ms": 18.6,
///       "throughput_tps": 41.2, "concurrency": 0.63,
///       "cache_hit_rate": 0.72, "context_tokens": 3200,
///       "ttft_samples": 10, "tpot_samples": 10, "unattributed": 0
///     }
///   }]
/// }
/// ```
///
/// Each provider's `window` is what its calls did there: `ttft_ms` and
/// `tpot_ms` are means over `ttft_samples` and `tpot_samples`,
/// `throughput_tps` divides output tokens by the window's seconds, and
/// `concurrency` is the mean calls in flight. `unattributed` counts the
/// requests a fallback, a hedge or a retry made more than one call of, left
/// out of the means and rates. A rate without a sample is `null`, not `0`.
async fn providers(State(admin): State<Arc<Admin>>) -> Json<Value> {
    let metrics = admin.process.log.metrics();
    let providers: Vec<Value> = admin
        .providers
        .iter()
        .map(|p| {
            let mut p = p.clone();
            let name = p["name"].as_str().unwrap_or_default().to_owned();
            let stats = admin.process.log.provider_stats(&name);
            p["requests"] = stats.requests.into();
            p["errors"] = stats.errors.into();
            p["avg_latency_ms"] = stats.avg_latency_ms().into();
            p["input_tokens"] = stats.input_tokens.into();
            p["output_tokens"] = stats.output_tokens.into();
            p["window"] = json!(metrics.stats(&name));
            p
        })
        .collect();
    Json(json!({
        "window": { "seconds": metrics.seconds, "capped": metrics.capped },
        "providers": providers,
    }))
}

/// `GET /ui/api/providers/series?minutes=30`: the same numbers as
/// `/ui/api/providers`' `window`, a minute at a time, oldest first, for a
/// line per provider. `minutes` is 30 unless given, at most 180.
///
/// ```json
/// {
///   "minutes": 30, "bucket_seconds": 60,
///   "from": "2026-10-11T09:00:00.000Z",
///   "providers": [{
///     "name": "openai",
///     "points": [{
///       "seconds": 60, "requests": 3, "errors": 0,
///       "input_tokens": 900, "output_tokens": 120,
///       "ttft_ms": 230, "tpot_ms": 18.6,
///       "throughput_tps": 2.0, "concurrency": 0.4,
///       "cache_hit_rate": 0.72, "context_tokens": 3200,
///       "ttft_samples": 3, "tpot_samples": 3, "unattributed": 0
///     }]
///   }]
/// }
/// ```
///
/// Points sit on wall-clock minutes, the newest being the minute now, and
/// `from` is when the oldest one began. Each point's `seconds` is the part
/// of its minute the gateway covered: 0 before it started, and short where
/// the kept requests (`request_log.history`) reach back only so far. A
/// minute it did not cover has `null` rates rather than a fast-looking
/// zero; one it covered without a call has `requests` 0 and rates of 0.
async fn provider_series(State(admin): State<Arc<Admin>>, Query(q): Query<Series>) -> Json<Value> {
    let minutes = q.minutes.unwrap_or(30).clamp(1, 180) as u32;
    let (series, from) = admin.process.log.metrics_series(minutes);
    let providers: Vec<Value> = admin
        .providers
        .iter()
        .map(|p| {
            let name = p["name"].as_str().unwrap_or_default();
            let points: Vec<Value> = (series.iter())
                .map(|point| {
                    // `seconds` is the point's own: how much of the minute
                    // the gateway was up for, so a point before it started
                    // holds no rates rather than fast ones.
                    let mut stats = json!(point.stats(name));
                    stats["seconds"] = json!(point.seconds);
                    stats
                })
                .collect();
            json!({ "name": name, "points": points })
        })
        .collect();
    Json(json!({
        "minutes": minutes,
        "bucket_seconds": crate::requests::BUCKET.as_secs(),
        "from": rfc3339(from),
        "providers": providers,
    }))
}

/// `GET /ui/api/mcp`: each MCP server (`name`, `transport` (`http` or
/// `stdio`), `target` (an HTTP server's origin or a stdio server's program name, no path, arguments or environment), `endpoint` (where clients reach
/// it), `credentials` (`gateway`, `client` or `none`)), its `requests`,
/// `errors`, `avg_latency_ms`, `status`: `idle` before a request,
/// `failing` if every request failed, else `ok`; and `enabled`, whether it
/// is switched on ([`switch_server`]).
async fn mcp(State(admin): State<Arc<Admin>>) -> Json<Value> {
    let servers: Vec<Value> = admin
        .mcp
        .iter()
        .map(|s| {
            let mut s = s.clone();
            let stats = admin
                .process
                .log
                .provider_stats(s["name"].as_str().unwrap_or_default());
            s["requests"] = stats.requests.into();
            s["errors"] = stats.errors.into();
            s["avg_latency_ms"] = stats.avg_latency_ms().into();
            let name = s["name"].as_str().unwrap_or_default();
            s["enabled"] = admin.process.switches.server_on(name).into();
            s["status"] = match (stats.requests, stats.errors) {
                (0, _) => "idle",
                (r, e) if r == e => "failing",
                _ => "ok",
            }
            .into();
            s
        })
        .collect();
    let uses = |used: &Option<(Vec<String>, ToolFilter)>| {
        used.as_ref()
            .map(|(servers, _)| json!({ "servers": servers }))
    };
    Json(json!({
        "servers": servers,
        "tool_loop": uses(&admin.tool_loop),
        "aggregate": uses(&admin.aggregate).map(|mut a| {
            a["endpoint"] = "/mcp".into();
            a
        }),
    }))
}

#[derive(Debug, Deserialize)]
struct Fresh {
    /// Ask the server again rather than answer from the last minute's list.
    refresh: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct Series {
    /// How many minutes of points to draw: 30 unless given, from 1 to 180.
    minutes: Option<i64>,
}

/// `GET /ui/api/statistics?minutes=1440`: what the requests moved, worth
/// and all, since the gateway began and a bucket at a time. A window of
/// a day or less is a point per minute; a longer one, up to the month
/// the ledger keeps, is a point per hour (`bucket_minutes` says which).
/// Points sit on wall-clock buckets like the providers' series; a bucket
/// without a finished request is `null`. `cost_estimated` is the price
/// list's worth of a bucket's tokens, in `currency`, and `None` for a
/// model it prices not; the price a request itself was charged at is a
/// different number, and stays in the log. A row per provider × model
/// the window knows sits in `models`, busiest last; a request with no
/// provider or model counts in the whole but has no row.
async fn statistics(State(admin): State<Arc<Admin>>, Query(q): Query<Series>) -> Json<Value> {
    let minutes = q.minutes.unwrap_or(1440).clamp(1, 30 * 24 * 60) as u32;
    let prices = admin.process.log.prices();
    Json(
        serde_json::to_value(
            admin
                .process
                .log
                .statistics()
                .report(minutes, prices.as_deref()),
        )
        .unwrap_or_default(),
    )
}

/// `GET /ui/api/mcp/{name}/tools[?refresh=true]`: the tools server `name`
/// lists now, asked through the gateway as a client asks (a stdio server
/// is started for it), each with whether the tool loop and the `/mcp`
/// aggregate offer it by their config, and whether it is switched on
/// (`enabled`, [`switch_tool`]); kept a minute, the switches read now.
///
/// ```json
/// { "tools": [{ "name": "read_file", "title": null, "description": "..",
///     "read_only": true, "destructive": null,
///     "tool_loop": true, "aggregate": false, "enabled": true }],
///   "took_ms": 812, "asked_at": "2026-10-13T09:30:00Z" }
/// ```
///
/// A server that would not list is `502`, its message saying why; an
/// unknown one `404`.
async fn mcp_tools(
    State(admin): State<Arc<Admin>>,
    Path(name): Path<String>,
    Query(q): Query<Fresh>,
) -> Response {
    if !admin.mcp.iter().any(|s| s["name"] == name.as_str()) {
        let message = format!("no MCP server named '{name}'");
        return auth::error(StatusCode::NOT_FOUND, "not_found_error", &message);
    }
    if q.refresh != Some(true)
        && let Some(listed) = admin.tools.get(&name)
    {
        return Json(switched(&admin, &name, listed)).into_response();
    }
    let started = Instant::now();
    let asked = tokio::time::timeout(
        crate::mcp_tools::TIMEOUT,
        crate::mcp_tools::list(&admin.gateway, &name),
    );
    let tools = match asked.await {
        Ok(Ok(tools)) => tools,
        Ok(Err(why)) => return auth::error(StatusCode::BAD_GATEWAY, "upstream_error", &why),
        Err(_) => {
            let why = format!(
                "it did not list its tools within {}s",
                crate::mcp_tools::TIMEOUT.as_secs()
            );
            return auth::error(StatusCode::GATEWAY_TIMEOUT, "upstream_error", &why);
        }
    };
    let offers = |used: &Option<(Vec<String>, ToolFilter)>, tool: &str| {
        used.as_ref().is_some_and(|(servers, filter)| {
            servers.contains(&name) && filter.offers(&format!("{name}__{tool}"))
        })
    };
    let tools: Vec<Value> = (tools.iter())
        .map(|t| {
            let mut tool = crate::mcp_tools::tool_json(t);
            let named = t["name"].as_str().unwrap_or_default();
            tool["tool_loop"] = offers(&admin.tool_loop, named).into();
            tool["aggregate"] = offers(&admin.aggregate, named).into();
            tool
        })
        .collect();
    let listed = json!({
        "tools": tools,
        "took_ms": started.elapsed().as_millis() as u64,
        "asked_at": rfc3339(std::time::SystemTime::now()),
    });
    admin.tools.insert(name.clone(), listed.clone());
    Json(switched(&admin, &name, listed)).into_response()
}

/// `listed`, the tools of server `name`, each with whether it is on now.
fn switched(admin: &Admin, name: &str, mut listed: Value) -> Value {
    let tools = listed["tools"].as_array_mut().into_iter().flatten();
    for tool in tools {
        let own = tool["name"].as_str().unwrap_or_default();
        tool["enabled"] = admin.process.switches.tool_on(name, own).into();
    }
    listed
}

/// `GET /ui/api/providers/{name}/models`: the provider's models, asked of
/// its vendor now, each card with metadata and whether the config exposes
/// it (`included`, by its `models.include`/`exclude` globs), the same
/// filter `/v1/models` and pricing see. The catalog is written as the
/// listings task writes it.
///
/// ```json
/// {
///   "provider": "openai",
///   "models": [{ "id": "gpt-5", "kind": "chat", "context_window": 400000,
///       "max_output_tokens": 128000, "pricing": { "input": 1.25, "output": 10 },
///       "capabilities": ["tools"], "included": true }],
///   "include": ["gpt-*"], "exclude": ["*-realtime*"],
///   "took_ms": 812, "asked_at": "2026-10-13T09:30:00Z"
/// }
/// ```
///
/// An unknown provider is `404`; one whose vendor speaks no API over HTTP
/// to list at (such as only passthrough) `409` (`not_listable`); one that
/// gave no list `502`, its message saying why.
async fn provider_models(State(admin): State<Arc<Admin>>, Path(name): Path<String>) -> Response {
    if !admin.providers.iter().any(|p| p["name"] == name.as_str()) {
        let message = format!("no provider named '{name}'");
        return auth::error(StatusCode::NOT_FOUND, "not_found_error", &message);
    }
    let started = Instant::now();
    let asked = tokio::time::timeout(crate::models::TIMEOUT, admin.models.collect_one(&name));
    let models = match asked.await {
        Ok(Ok(models)) => models,
        Ok(Err(crate::models::ListOneError::Unknown)) => {
            let message = format!("no provider named '{name}'");
            return auth::error(StatusCode::NOT_FOUND, "not_found_error", &message);
        }
        Ok(Err(crate::models::ListOneError::NotListable)) => {
            let message = format!("provider '{name}' has no list of models to ask for");
            return auth::error(StatusCode::CONFLICT, "not_listable", &message);
        }
        Ok(Err(crate::models::ListOneError::Failed(why))) => {
            return auth::error(StatusCode::BAD_GATEWAY, "upstream_error", &why);
        }
        Err(_) => {
            let why = format!(
                "it did not list its models within {}s",
                crate::models::TIMEOUT.as_secs()
            );
            return auth::error(StatusCode::GATEWAY_TIMEOUT, "upstream_error", &why);
        }
    };
    let models: Vec<Value> = models
        .into_iter()
        .filter_map(|(card, included)| {
            let mut model = serde_json::to_value(&card).ok()?;
            model["included"] = included.into();
            Some(model)
        })
        .collect();
    let filter = admin.model_filters.get(&name);
    Json(json!({
        "provider": name,
        "models": models,
        "include": filter.map_or(Vec::<String>::new(), |f| f.include.clone()),
        "exclude": filter.map_or(Vec::<String>::new(), |f| f.exclude.clone()),
        "took_ms": started.elapsed().as_millis() as u64,
        "asked_at": rfc3339(std::time::SystemTime::now()),
    }))
    .into_response()
}

/// The body of a models save: `{ "include": ["gpt-*"], "exclude": [] }`.
#[derive(Debug, Deserialize)]
struct ProviderModels {
    /// The models to expose, each a glob with `*`; all, if empty.
    #[serde(default)]
    include: Vec<String>,
    /// The models to hide, each a glob with `*`; wins over `include`.
    #[serde(default)]
    exclude: Vec<String>,
}

/// `PUT /ui/api/providers/{name}/models`: writes the provider's
/// `models.include`/`exclude` globs into the config file, for a reload to
/// apply; `204` with no body. An unknown provider is `404`; a config of
/// no file `409` (`config_unwritable`); a body that says nothing `400`.
/// It does not reload: the UI calls `POST /ui/api/reload` after saving.
async fn save_provider_models(
    State(admin): State<Arc<Admin>>,
    Path(name): Path<String>,
    body: Result<Json<ProviderModels>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return auth::error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "the body is `{{\"include\": [...], \"exclude\": [...]}}`",
        );
    };
    match edit_file(&admin, &name, |text| {
        config_edit::models(text, &name, &body.include, &body.exclude)
    }) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(response) => *response,
    }
}

/// Reads the config file under the edit lock, hands `edit` its text and
/// writes the text it answers back in place, as it was, comments and all
/// (a temp file, then a rename). `Err` is the response to give: an unknown
/// provider `404` (as `edit` says), a config of no file or one it cannot
/// write `409` (`config_unwritable`). It does not reload: the UI does after
/// saving.
fn edit_file(
    admin: &Admin,
    name: &str,
    edit: impl FnOnce(&str) -> Result<String, String>,
) -> Result<(), Box<Response>> {
    let refuse = |status: StatusCode, kind: &str, message: &str| {
        Box::new(auth::error(status, kind, message))
    };
    if !admin.providers.iter().any(|p| p["name"] == name) {
        return Err(refuse(
            StatusCode::NOT_FOUND,
            "not_found_error",
            &format!("no provider named '{name}'"),
        ));
    }
    let Some(path) = admin.source.file_path() else {
        return Err(refuse(
            StatusCode::CONFLICT,
            "config_unwritable",
            "the gateway's config comes from the environment or another source, not a file it can edit",
        ));
    };
    let _guard = admin.edit_lock.lock();
    let unwritable = |e: std::io::Error| {
        refuse(
            StatusCode::CONFLICT,
            "config_unwritable",
            &format!("{}: {e}", path.display()),
        )
    };
    let text = std::fs::read_to_string(path).map_err(unwritable)?;
    let edited = edit(&text).map_err(|e| refuse(StatusCode::NOT_FOUND, "not_found_error", &e))?;
    let temp = path.with_extension("toml.tmp");
    let wrote = std::fs::write(&temp, edited).and_then(|()| std::fs::rename(&temp, path));
    wrote.map_err(unwritable)
}

/// `PUT /ui/api/providers/{name}` with `{ "enabled": false }` switches
/// provider `name` off (`true` on again): `enabled = false` is written into
/// its `[providers.NAME]` table, for a reload to apply, and `204` answers.
/// Switched off, no request goes to it: a route's candidate falls to its
/// next, a `provider/model` prefix to the kind's default, and its models
/// are neither listed nor picked. An unknown provider `404`; a config of
/// no file `409` (`config_unwritable`); a body that says nothing `400`.
/// It does not reload: the UI calls `POST /ui/api/reload` after switching.
async fn switch_provider(
    State(admin): State<Arc<Admin>>,
    Path(name): Path<String>,
    body: Result<Json<Switch>, JsonRejection>,
) -> Response {
    let enabled = match body {
        Ok(Json(Switch { enabled })) => enabled,
        Err(why) => {
            return auth::error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!(
                    "the body is `{{\"enabled\": true|false}}`: {}",
                    why.body_text()
                ),
            );
        }
    };
    match edit_file(&admin, &name, |text| {
        config_edit::enabled(text, &name, enabled)
    }) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(response) => *response,
    }
}

/// The body of a switch: `{ "enabled": false }`.
#[derive(Debug, Deserialize)]
struct Switch {
    enabled: bool,
}

/// Sets the switch `set` with what `body` says, for the server `name`:
/// `204`; an unknown server `404`, a body that says nothing `400`.
fn switch(
    admin: &Admin,
    name: &str,
    body: Result<Json<Switch>, JsonRejection>,
    set: impl FnOnce(bool),
) -> Response {
    if !admin.mcp.iter().any(|s| s["name"] == name) {
        let message = format!("no MCP server named '{name}'");
        return auth::error(StatusCode::NOT_FOUND, "not_found_error", &message);
    }
    match body {
        Ok(Json(Switch { enabled })) => {
            set(enabled);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(why) => auth::error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            &format!(
                "the body is `{{\"enabled\": true|false}}`: {}",
                why.body_text()
            ),
        ),
    }
}

/// `PUT /ui/api/mcp/{name}` with `{ "enabled": false }` turns the tool
/// server `name` off (`true` on again): the tool loop and `/mcp` offer none
/// of its tools, and `/mcp/{name}` refuses its clients (`403
/// tool_server_off`). `204`; an unknown server `404`. In memory only: kept
/// across reloads, lost on a restart.
async fn switch_server(
    State(admin): State<Arc<Admin>>,
    Path(name): Path<String>,
    body: Result<Json<Switch>, JsonRejection>,
) -> Response {
    let switches = &admin.process.switches;
    switch(&admin, &name, body, |on| switches.set_server(&name, on))
}

/// `PUT /ui/api/mcp/{name}/tools/{tool}` with `{ "enabled": false }` turns
/// the tool `tool` (its own name) of server `name` off (`true` on again):
/// the tool loop and `/mcp` neither offer it nor call it; `/mcp/{name}`,
/// which relays the server as it is, still does. `204`; an unknown server
/// `404` (any tool name may be switched). In memory only, as a server's.
async fn switch_tool(
    State(admin): State<Arc<Admin>>,
    Path((name, tool)): Path<(String, String)>,
    body: Result<Json<Switch>, JsonRejection>,
) -> Response {
    let switches = &admin.process.switches;
    switch(&admin, &name, body, |on| {
        switches.set_tool(&name, &tool, on)
    })
}

/// `GET /ui/api/routes`: the formats served, each kind's default, the
/// routes with each candidate's price and the router's record of it, and
/// whether the candidate's provider is switched on (`enabled`: an off one
/// is passed over, [`switch_provider`]).
///
/// ```json
/// { "serve": [{ "format": "openai-chat", "kind": "chat", "endpoints": [".."] }],
///   "defaults": [{ "kind": "chat", "provider": "openai" }],
///   "rules": [{ "name": "smart", "glob": false, "pick": "first",
///     "needs": [], "clients": [], "kinds": [], "fallback": true,
///     "hedge_ms": null, "tries": 1,
///     "to": [{ "target": "anthropic/claude-haiku-5-5", "provider": "anthropic",
///       "model": "claude-haiku-5-5", "weight": 1, "enabled": true,
///       "price": { "input": 15, "output": 75 },
///       "seen": { "latency_ms": 840.2, "error_rate": 0, "calls": 12,
///         "failures": 0, "cooling": false } }] }] }
/// ```
///
/// A candidate's `price` and `seen` are of the model it is sent, so `null`
/// for one that sends each request its own, as a glob's do.
async fn routes(State(admin): State<Arc<Admin>>) -> Json<Value> {
    let routes = &admin.routes;
    let rules: Vec<Value> = (routes.rules().iter())
        .map(|rule| {
            let to: Vec<Value> = (rule.to.iter())
                .map(|c| {
                    // A glob's candidate sends each request its own model,
                    // unless it names one.
                    let model = match rule.is_glob() {
                        true => c.model.clone().filter(|m| !m.contains("{model}")),
                        false => c.model_for(Some(&rule.name)),
                    };
                    let mut row = json!({
                        "target": c.to_string(),
                        "provider": c.provider,
                        "model": model,
                        "weight": c.weight,
                        "enabled": admin.provider_on(&c.provider),
                        "price": null,
                        "seen": null,
                    });
                    if let Some(model) = &model {
                        row["price"] = price(routes, &c.provider, model);
                        row["seen"] = seen(routes, &c.provider, model);
                    }
                    row
                })
                .collect();
            json!({
                "name": rule.name,
                "glob": rule.is_glob(),
                "pick": rule.pick.name(),
                "needs": rule.needs,
                "clients": rule.clients,
                "kinds": rule.kinds,
                "fallback": rule.fallback,
                "hedge_ms": rule.hedge.map(|h| h.as_millis() as u64),
                "tries": rule.backoff.tries(),
                "to": to,
            })
        })
        .collect();
    let defaults = routes.defaults();
    let defaults = defaults
        .iter()
        .map(|(kind, provider)| json!({ "kind": kind, "provider": provider }));
    Json(json!({
        "serve": admin.serve,
        "defaults": defaults.collect::<Vec<_>>(),
        "rules": rules,
    }))
}

/// A model's price, per million tokens, as the router reads it; `null` if
/// unknown.
fn price(routes: &Routes, provider: &str, model: &str) -> Value {
    json!(routes.catalog().get(provider, model).and_then(|m| m.price))
}

/// The router's record of `model` of `provider`; `null` before its first call.
fn seen(routes: &Routes, provider: &str, model: &str) -> Value {
    routes
        .stats()
        .seen(provider, model)
        .map_or(Value::Null, |s| {
            json!({
                "latency_ms": s.latency_ms,
                "error_rate": s.error_rate,
                "calls": s.calls,
                "failures": s.failures,
                "cooling": s.cooling,
            })
        })
}

#[derive(Debug, Deserialize)]
struct Explain {
    model: Option<String>,
    kind: Option<String>,
    client: Option<String>,
}

/// `GET /ui/api/routes/explain?model=M&kind=chat&client=NAME`: where a
/// request would go now, sending nothing: why, in which order, and the
/// candidates passed over.
///
/// ```json
/// { "by": { "type": "rule", "name": "smart" }, "pick": "cheapest",
///   "mode": "fallback",
///   "to": [{ "provider": "openai", "model": "gpt-5-mini",
///     "price": { "input": 0.25, "output": 2 }, "seen": null }],
///   "passed": [{ "candidate": "smart → gemini", "why": "lacks tools" }] }
/// ```
///
/// `by.type` is `rule`, `named` (`provider/model`), `listed` (by the
/// provider's model listing) or `default`; `mode` is `single`, `fallback` or `hedge`. A
/// request no provider serves is `{ "by": null }`; one naming a provider
/// switched off is refused as the request is: `403 provider_off`.
async fn explain(State(admin): State<Arc<Admin>>, Query(q): Query<Explain>) -> Response {
    let kind = q.kind.as_deref().unwrap_or("chat");
    let Some((kind, format)) = admin.kinds.iter().find(|(k, _)| *k == kind) else {
        let message = format!("no format of kind '{kind}' is served");
        return auth::error(StatusCode::BAD_REQUEST, "invalid_request_error", &message);
    };
    let model = q.model.as_deref().map(str::trim).filter(|m| !m.is_empty());
    let off = model
        .and_then(|m| m.split_once('/'))
        .map(|(provider, _)| provider)
        .filter(|provider| {
            admin
                .providers
                .iter()
                .any(|p| p["name"] == *provider && p["enabled"] == false)
        });
    if let Some(provider) = off {
        let message = format!("the provider '{provider}' is switched off");
        return auth::error(StatusCode::FORBIDDEN, "provider_off", &message);
    }
    let ask = Ask {
        kind,
        format,
        model,
        client: q.client.as_deref(),
        tools: true,
    };
    let Some(planned) = admin.routes.plan(&ask) else {
        return Json(json!({ "by": null })).into_response();
    };
    let (by, rule) = match &planned.by {
        By::Rule(rule) => (json!({ "type": "rule", "name": rule.name }), Some(rule)),
        By::Named => (json!({ "type": "named" }), None),
        By::Listed => (json!({ "type": "listed" }), None),
        By::Default => (json!({ "type": "default" }), None),
    };
    let mode = match rule {
        Some(rule) if rule.hedge.is_some() => "hedge",
        Some(_) if planned.to.len() > 1 => "fallback",
        _ => "single",
    };
    let to: Vec<Value> = (planned.to.iter())
        .map(|c| {
            let model = c.model.as_deref().unwrap_or_default();
            json!({
                "provider": c.provider,
                "model": c.model,
                "price": price(&admin.routes, &c.provider, model),
                "seen": seen(&admin.routes, &c.provider, model),
            })
        })
        .collect();
    let passed = planned.passed.iter();
    // The router passes a switched-off provider over as one serving no such
    // kind; the real reason is clearer. A candidate is `rule → provider`
    // or `rule → provider/model`.
    let off = |candidate: &str| {
        let Some((_, target)) = candidate.split_once(" → ") else {
            return false;
        };
        let provider = target.split('/').next().unwrap_or_default();
        admin
            .providers
            .iter()
            .any(|p| p["name"] == provider && p["enabled"] == false)
    };
    let passed = passed.map(|(candidate, why)| {
        let why = match off(candidate) {
            true => "switched off",
            false => why,
        };
        json!({ "candidate": candidate, "why": why })
    });
    Json(json!({
        "by": by,
        "pick": rule.map(|r| r.pick.name()),
        "mode": mode,
        "to": to,
        "passed": passed.collect::<Vec<_>>(),
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct Recent {
    limit: Option<usize>,
    #[serde(flatten)]
    filter: Filter,
}

/// `GET /ui/api/requests?limit=N`: the last requests, newest first, narrowed
/// by the export's filters (`kind`, `status`, `provider`, `client`, `model`,
/// `q`, `since`).
async fn requests(State(admin): State<Arc<Admin>>, Query(q): Query<Recent>) -> Json<Value> {
    let requests = admin.process.log.recent(q.limit.unwrap_or(100), &q.filter);
    Json(json!({ "requests": requests }))
}

#[derive(Debug, Deserialize)]
struct ExportQuery {
    /// `jsonl` (the default) or `csv`.
    format: Option<String>,
    #[serde(flatten)]
    filter: Filter,
}

/// `GET /ui/api/requests/export?format=jsonl|csv`: the kept requests,
/// oldest first, one record per line (`jsonl`, the records of
/// `/ui/api/requests`; or `csv` with a header row), as a download. The
/// filters narrow it as the UI's do, all optional: `kind`; `status` (`ok`,
/// `error`, `pending`, or a class such as `2xx`); `provider`; `client` (a key's name); `model`;
/// `q` (free text, matched in any case against the model and the path);
/// `since` (an RFC 3339 time, or a date for its midnight UTC; 400 if
/// neither).
async fn export(State(admin): State<Arc<Admin>>, Query(q): Query<ExportQuery>) -> Response {
    let (content_type, name, header): (_, _, Option<&str>) = match q.format.as_deref() {
        None | Some("jsonl") => ("application/x-ndjson", "requests.jsonl", None),
        Some("csv") => ("text/csv; charset=utf-8", "requests.csv", Some(CSV_HEADER)),
        Some(other) => {
            let message = format!("format: '{other}' is not jsonl or csv");
            return auth::error(StatusCode::BAD_REQUEST, "invalid_request_error", &message);
        }
    };
    let csv = header.is_some();
    let line = move |r: RequestRecord| {
        let line = match csv {
            true => csv_row(&r),
            false => serde_json::to_string(&r).unwrap_or_default(),
        };
        Ok::<_, Infallible>(format!("{line}\n"))
    };
    let head = header.map(|h| Ok(format!("{h}\n")));
    let rows = admin.process.log.export(&q.filter).into_iter().map(line);
    let body = Body::from_stream(stream::iter(head.into_iter().chain(rows)));
    let headers = [
        (CONTENT_TYPE, HeaderValue::from_static(content_type)),
        (
            CONTENT_DISPOSITION,
            HeaderValue::from_str(&format!("attachment; filename=\"{name}\""))
                .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
        ),
        (CACHE_CONTROL, HeaderValue::from_static("no-store")),
    ];
    (headers, body).into_response()
}

async fn request(State(admin): State<Arc<Admin>>, Path(id): Path<String>) -> Response {
    match admin.process.log.get(&id) {
        Some(record) => Json(record).into_response(),
        None => not_found().await,
    }
}

/// `GET /ui/api/clients`: each client key's finished requests, by name
/// (`name`, `requests`, `errors`, `avg_latency_ms`, `input_tokens`,
/// `output_tokens`), with `cost_usd` once one of its requests had a cost:
///
/// ```json
/// { "clients": [{ "name": "app", "requests": 40, "errors": 1,
///     "avg_latency_ms": 812, "input_tokens": 12000, "output_tokens": 3000,
///     "cost_usd": 0.42 }] }
/// ```
///
/// Empty without client keys, and before their first request finishes. Counts
/// every finished request since the gateway started, across reloads.
async fn clients(State(admin): State<Arc<Admin>>) -> Json<Value> {
    let clients: Vec<Value> = (admin.process.log.clients().iter())
        .map(|(name, s)| {
            let mut row = json!({
                "name": name,
                "requests": s.requests,
                "errors": s.errors,
                "avg_latency_ms": s.avg_latency_ms(),
                "input_tokens": s.input_tokens,
                "output_tokens": s.output_tokens,
            });
            if let Some(cost) = s.cost_usd {
                row["cost_usd"] = cost.into();
            }
            row
        })
        .collect();
    Json(json!({ "clients": clients }))
}

async fn not_found() -> Response {
    not_found_response()
}

fn not_found_response() -> Response {
    auth::error(StatusCode::NOT_FOUND, "not_found_error", "not found")
}

/// Every request as it starts and finishes, with a comment each 15 s,
/// until the server stops.
async fn events(
    State(admin): State<Arc<Admin>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let receiver = admin.process.log.subscribe();
    let events = stream::unfold(receiver, |mut receiver| async move {
        loop {
            match receiver.recv().await {
                Ok(json) => {
                    let event = Event::default().event("request").data(&*json);
                    return Some((Ok(event), receiver));
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return None,
            }
        }
    });
    let mut stopping = admin.process.stopping.subscribe();
    let stopped = async move {
        let _ = stopping.wait_for(|stop| *stop).await;
    };
    Sse::new(events.take_until(stopped)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    )
}

/// The UI's file at `path`, or its index for a path of the app's own; a
/// missing file under `assets/` is a 404.
fn asset(path: &str) -> Response {
    let file = |path: &str| assets::ASSETS.iter().find(|(name, _)| *name == path);
    let found = match path.starts_with("assets/") {
        true => file(path),
        false => file(path).or_else(|| file("index.html")),
    };
    let Some(&(name, bytes)) = found else {
        return not_found_response();
    };
    let cache = match name.starts_with("assets/") {
        true => "public, max-age=31536000, immutable",
        false => "no-cache",
    };
    let headers = [
        (CONTENT_TYPE, HeaderValue::from_static(content_type(name))),
        (CACHE_CONTROL, HeaderValue::from_static(cache)),
    ];
    (headers, bytes).into_response()
}

fn content_type(name: &str) -> &'static str {
    let extension = name.rsplit_once('.').map_or("", |(_, e)| e);
    match extension {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{Method, Request};
    use respan_gateway_http::http_body_util::BodyExt;
    use tower::ServiceExt;

    use crate::App;
    use mockllm::{FakeAnthropic, FakeOpenAi};

    const TOOLS: &str = "[tools]\na = { url = \"http://a.test/mcp\" }\n";

    async fn send(app: &App, method: Method, path: &str, body: &str) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(Body::from(body.to_owned()))
            .unwrap_or_else(|e| panic!("{e}"));
        let response = app.router().oneshot(request).await;
        let response = response.unwrap_or_else(|never| match never {});
        let status = response.status();
        let bytes = response.into_body().collect().await;
        let bytes = bytes.map(|b| b.to_bytes()).unwrap_or_default();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn clients_list_their_keys_stats() {
        let config = || Config::parse(TOOLS).unwrap_or_else(|e| panic!("{e}"));
        let app = App::new(config()).unwrap_or_else(|e| panic!("{e}"));
        let (status, listed) = send(&app, Method::GET, "/ui/api/clients", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed, json!({ "clients": [] }));
    }

    #[tokio::test]
    async fn a_server_switched_off_stays_off_across_a_reload_and_is_refused() {
        let config = || Config::parse(TOOLS).unwrap_or_else(|e| panic!("{e}"));
        let app = App::new(config())
            .unwrap_or_else(|e| panic!("{e}"))
            .reload_from(move || Ok(config()));
        let enabled = |listed: &Value| listed["servers"][0]["enabled"].clone();
        let (_, listed) = send(&app, Method::GET, "/ui/api/mcp", "").await;
        assert_eq!(enabled(&listed), json!(true));

        let off = r#"{"enabled": false}"#;
        let (status, _) = send(&app, Method::PUT, "/ui/api/mcp/a", off).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = send(&app, Method::PUT, "/ui/api/mcp/nope", off).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = send(&app, Method::PUT, "/ui/api/mcp/a", "{}").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = send(&app, Method::PUT, "/ui/api/mcp/a/tools/x", off).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = send(&app, Method::GET, "/ui/api/mcp/a", "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        assert!(app.reload().is_ok());
        let (_, listed) = send(&app, Method::GET, "/ui/api/mcp", "").await;
        assert_eq!(enabled(&listed), json!(false));
        let hello = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} });
        let (status, refused) = send(&app, Method::POST, "/mcp/a", &hello.to_string()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
        assert_eq!(
            refused["error"]["data"]["code"], "tool_server_off",
            "{refused}"
        );

        let on = r#"{"enabled": true}"#;
        let (status, _) = send(&app, Method::PUT, "/ui/api/mcp/a", on).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, listed) = send(&app, Method::GET, "/ui/api/mcp", "").await;
        assert_eq!(enabled(&listed), json!(true));
    }

    #[tokio::test]
    async fn a_provider_s_models_are_listed_with_which_the_config_exposes_each() {
        let anthropic = FakeAnthropic::start().await;
        let config = format!(
            "providers = {{ claude = {{ vendor = 'anthropic', base_url = '{}', key = 'sk-ant', models = {{ exclude = ['*-opus-*'] }} }}, plain = {{ vendor = 'anthropic', base_url = '{}', key = 'sk-ant' }} }}\n",
            anthropic.base_url(),
            anthropic.base_url(),
        );
        let app = App::new(Config::parse(&config).unwrap_or_else(|e| panic!("{e}")))
            .unwrap_or_else(|e| panic!("{e}"));
        let (status, listed) = send(&app, Method::GET, "/ui/api/providers/claude/models", "").await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        let models = listed["models"].as_array().expect("models");
        assert!(!models.is_empty());
        assert!(
            models
                .iter()
                .all(|m| m["id"].as_str().expect("model id").contains("-opus-")
                    == (m["included"] == json!(false))),
            "every *-opus-* is excluded, the rest included"
        );
        assert!(
            models.iter().any(|m| m["included"] == json!(true)),
            "the rest are included"
        );
        assert!(listed["asked_at"].is_string());
        assert_eq!(listed["provider"], json!("claude"));

        // A provider without a filter exposes every model.
        let (status, listed) = send(&app, Method::GET, "/ui/api/providers/plain/models", "").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            listed["models"]
                .as_array()
                .expect("models")
                .iter()
                .all(|m| m["included"] == json!(true)),
        );

        // An unknown provider is 404.
        let (status, _) = send(&app, Method::GET, "/ui/api/providers/nope/models", "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// A call through the gateway lands in the statistics: the whole, a
    /// row per provider × model, and the estimate the price list makes of
    /// a model it prices.
    #[tokio::test]
    async fn statistics_counts_a_call_and_estimates_its_worth() {
        let anthropic = FakeAnthropic::start().await;
        anthropic.answer(mockllm::Answer::text("hi"));
        let config = format!(
            "providers = {{ claude = {{ vendor = 'anthropic', base_url = '{}', key = 'sk-ant' }} }}\n",
            anthropic.base_url(),
        );
        let app = App::new(Config::parse(&config).unwrap_or_else(|e| panic!("{e}")))
            .unwrap_or_else(|e| panic!("{e}"));

        let body = json!({ "model": "claude-x", "max_tokens": 8,
            "messages": [{ "role": "user", "content": "hi" }] });
        let (status, _) = send(&app, Method::POST, "/v1/messages", &body.to_string()).await;
        assert_eq!(status, StatusCode::OK);
        app.gateway().idle().await;

        let (status, stats) = send(&app, Method::GET, "/ui/api/statistics?minutes=5", "").await;
        assert_eq!(status, StatusCode::OK, "{stats}");
        assert_eq!(stats["minutes"], json!(5));
        assert_eq!(stats["bucket_seconds"], json!(60));
        assert!(stats["from"].is_string(), "{stats}");
        let points = stats["points"].as_array().expect("points");
        assert_eq!(points.len(), 5);
        let now = points.last().expect("the minute now");
        assert_eq!(now["requests"], json!(1));
        assert!(
            now["input_tokens"].as_u64().unwrap_or_default() > 0,
            "{now}"
        );
        assert!(
            now["output_tokens"].as_u64().unwrap_or_default() > 0,
            "{now}"
        );
        // No list prices claude-x, so the minute costs nothing estimated.
        assert_eq!(now["cost_estimated"], Value::Null);
        assert!(stats["total"]["requests"].as_u64().unwrap_or_default() >= 1);
        let models = stats["models"].as_array().expect("models");
        assert_eq!(models.len(), 1, "{stats}");
        assert_eq!(models[0]["provider"], json!("claude"));
        assert_eq!(models[0]["model"], json!("claude-x"));
        assert_eq!(models[0]["requests"], json!(1));
        assert_eq!(models[0]["cost_estimated"], Value::Null);
        // A long window is hour buckets, a point an hour for the week asked.
        let (_, stats) = send(&app, Method::GET, "/ui/api/statistics?minutes=9000", "").await;
        assert_eq!(stats["minutes"], json!(9000));
        assert_eq!(stats["bucket_minutes"], json!(60));
        assert_eq!(stats["points"].as_array().map(Vec::len), Some(9000 / 60));
        // And a month is all it keeps.
        let (_, stats) = send(&app, Method::GET, "/ui/api/statistics?minutes=60000", "").await;
        assert_eq!(stats["minutes"], json!(30 * 24 * 60));
        assert_eq!(stats["points"].as_array().map(Vec::len), Some(30 * 24));
    }

    #[tokio::test]
    async fn a_provider_s_series_is_a_point_per_minute_oldest_first() {
        let anthropic = FakeAnthropic::start().await;
        anthropic.answer(mockllm::Answer::text("hi"));
        let config = format!(
            "providers = {{ claude = {{ vendor = 'anthropic', base_url = '{}', key = 'sk-ant' }} }}
",
            anthropic.base_url(),
        );
        let app = App::new(Config::parse(&config).unwrap_or_else(|e| panic!("{e}")))
            .unwrap_or_else(|e| panic!("{e}"));

        let body = json!({ "model": "claude-x", "max_tokens": 8,
            "messages": [{ "role": "user", "content": "hi" }] });
        let (status, _) = send(&app, Method::POST, "/v1/messages", &body.to_string()).await;
        assert_eq!(status, StatusCode::OK);
        app.gateway().idle().await;

        let (status, series) =
            send(&app, Method::GET, "/ui/api/providers/series?minutes=5", "").await;
        assert_eq!(status, StatusCode::OK, "{series}");
        assert_eq!(series["minutes"], json!(5));
        assert_eq!(series["bucket_seconds"], json!(60));
        let points = series["providers"][0]["points"]
            .as_array()
            .expect("points")
            .clone();
        assert_eq!(points.len(), 5);
        // The call is in the minute now; the ones before the gateway
        // started cover no time at all, so they hold no numbers.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let (_, series) = send(&app, Method::GET, "/ui/api/providers/series?minutes=5", "").await;
        assert!(series["from"].is_string(), "{series}");
        let points = series["providers"][0]["points"]
            .as_array()
            .expect("points")
            .clone();
        assert_eq!(points[4]["requests"], json!(1));
        assert!(
            points[4]["seconds"].as_f64().unwrap_or_default() > 0.0,
            "{points:?}"
        );
        assert_eq!(points[0]["seconds"], json!(0.0));
        assert_eq!(points[0]["requests"], json!(0));
        assert_eq!(points[0]["throughput_tps"], Value::Null);
        // It asked for five minutes; more than 180 is cut to 180.
        let (_, long) = send(
            &app,
            Method::GET,
            "/ui/api/providers/series?minutes=900",
            "",
        )
        .await;
        assert_eq!(long["minutes"], json!(180));
        assert_eq!(
            long["providers"][0]["points"].as_array().map(Vec::len),
            Some(180)
        );
    }

    /// A provider switched off from the admin API is `enabled = false` in the
    /// file; a reload applies it: the provider is listed off, routes nothing
    /// and `/v1/models` leaves its models out. Switched on, the key goes and
    /// it is back.
    #[tokio::test]
    async fn a_provider_switched_off_is_written_to_the_config_file_and_applied_by_a_reload() {
        let (openai, other) = (FakeOpenAi::start().await, FakeOpenAi::start().await);
        let dir = std::env::temp_dir().join(format!("respan-test-switch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let path = dir.join("gateway.toml");
        std::fs::write(
            &path,
            format!(
                "[providers.openai]\nvendor = 'openai'\nbase_url = '{}'\nkey = 'sk'\n[providers.other]\nvendor = 'openai'\nbase_url = '{}'\nkey = 'sk'\n[plugins.routing]\nlistings = false\n",
                openai.base_url(),
                other.base_url(),
            ),
        )
        .expect("written");
        let load = {
            let path = path.clone();
            move || Config::load(&path)
        };
        let app = App::new(load().unwrap_or_else(|e| panic!("{e}")))
            .unwrap_or_else(|e| panic!("{e}"))
            .reload_from(load);
        let enabled = |listed: &Value, name: &str| {
            listed["providers"]
                .as_array()
                .expect("providers")
                .iter()
                .find(|p| p["name"] == name)
                .map_or(Value::Null, |p| p["enabled"].clone())
        };
        let (_, listed) = send(&app, Method::GET, "/ui/api/providers", "").await;
        assert_eq!(enabled(&listed, "openai"), json!(true));

        // Off: written, then applied by a reload.
        let off = r#"{"enabled": false}"#;
        let (status, _) = send(&app, Method::PUT, "/ui/api/providers/openai", off).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let text = std::fs::read_to_string(&path).expect("read back");
        assert!(text.contains("enabled = false"), "{text}");
        assert!(app.reload().is_ok());
        let (_, listed) = send(&app, Method::GET, "/ui/api/providers", "").await;
        assert_eq!(enabled(&listed, "openai"), json!(false));
        assert_eq!(enabled(&listed, "other"), json!(true));
        let (_, routes) = send(&app, Method::GET, "/ui/api/routes", "").await;
        let defaults: Vec<String> = routes["defaults"]
            .as_array()
            .expect("defaults")
            .iter()
            .map(|d| d["provider"].as_str().expect("provider").to_owned())
            .collect();
        assert!(!defaults.contains(&"openai".to_owned()), "{routes}");

        // A request naming it is refused; one not naming it goes to the
        // default that is on.
        other.answer(mockllm::Answer::text("hi"));
        let named =
            json!({ "model": "openai/gpt-x", "messages": [{ "role": "user", "content": "hi" }] });
        let (status, refused) = send(
            &app,
            Method::POST,
            "/v1/chat/completions",
            &named.to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
        assert_eq!(refused["error"]["code"], "provider_off", "{refused}");
        let (status, explained) = send(
            &app,
            Method::GET,
            "/ui/api/routes/explain?model=openai/gpt-x",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{explained}");
        let plain = json!({ "model": "gpt-x", "messages": [{ "role": "user", "content": "hi" }] });
        let (status, _) = send(
            &app,
            Method::POST,
            "/v1/chat/completions",
            &plain.to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        app.gateway().idle().await;
        assert!(
            openai.requests().is_empty(),
            "the off provider is never called"
        );
        assert_eq!(other.requests().len(), 1, "the default that is on answers");

        // On again: the key is gone, and so is the switch in the listing.
        let on = r#"{"enabled": true}"#;
        let (status, _) = send(&app, Method::PUT, "/ui/api/providers/openai", on).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let text = std::fs::read_to_string(&path).expect("read back");
        assert!(!text.contains("enabled"), "{text}");
        let (status, _) = send(&app, Method::PUT, "/ui/api/providers/nope", off).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = send(&app, Method::PUT, "/ui/api/providers/openai", "{}").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_models_save_is_written_to_the_config_file() {
        let dir = std::env::temp_dir().join(format!("respan-test-models-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let path = dir.join("gateway.toml");
        std::fs::write(
            &path,
            "[providers.claude]\nvendor = 'anthropic'\nkey = 'sk-ant'\n",
        )
        .expect("written");
        let config = Config::load(&path).unwrap_or_else(|e| panic!("{e}"));
        let app = App::new(config).unwrap_or_else(|e| panic!("{e}"));

        let save = r#"{"include": ["claude-sonnet-*"], "exclude": ["*-dated"]}"#;
        let (status, _) = send(&app, Method::PUT, "/ui/api/providers/claude/models", save).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let text = std::fs::read_to_string(&path).expect("read back");
        assert!(text.contains("[providers.claude.models]"), "{text}");
        assert!(
            text.contains("'claude-sonnet-*'") || text.contains("\"claude-sonnet-*\""),
            "{text}"
        );
        assert!(text.contains("vendor = 'anthropic'"), "{text}");
        assert!(
            text.contains("exclude = ['*-dated']") || text.contains("exclude = [\"*-dated\"]"),
            "{text}"
        );

        // A config of no file is 409, and an unknown provider 404.
        let inline = App::new(
            Config::parse("[providers.claude]\nvendor = 'anthropic'\nkey = 'sk-ant'")
                .unwrap_or_else(|e| panic!("{e}")),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let (status, _) = send(
            &inline,
            Method::PUT,
            "/ui/api/providers/claude/models",
            save,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = send(&inline, Method::PUT, "/ui/api/providers/nope/models", save).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = send(
            &inline,
            Method::PUT,
            "/ui/api/providers/claude/models",
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "still not writable");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
