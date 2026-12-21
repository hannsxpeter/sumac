//! MCP server construction and transport serving.
//!
//! This module is the main bridge from parsed skills to runnable MCP servers.
//! It supports both local stdio serving and remote streamable HTTP serving.

pub mod handler;
mod wrap;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

use axum::{
    extract::DefaultBodyLimit,
    extract::Request,
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use notify::{Config as NotifyConfig, RecommendedWatcher, RecursiveMode, Watcher};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, GetPromptRequestParams, GetPromptResponse,
    ListPromptsResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
    ReadResourceRequestParams, ReadResourceResponse, ServerInfo,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, tower::StreamableHttpService, StreamableHttpServerConfig,
};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use tokio::time::{sleep, Duration};
use tokio_util::sync::CancellationToken;
use tower::limit::ConcurrencyLimitLayer;
use tower_http::limit::RequestBodyLimitLayer;

use crate::discovery_snapshots;
use crate::error::{Result, SxmcError};
use crate::skills::discovery;
use crate::skills::parser;

use self::handler::SkillsServer;
pub use self::wrap::{
    build_wrapped_cli_server, serve_wrapped_cli_http, serve_wrapped_cli_stdio, WrappedCliOptions,
};

#[derive(Clone, Debug)]
pub struct HttpAuth {
    header_name: HeaderName,
    header_value: HeaderValue,
}

#[derive(Clone, Debug, Default)]
struct HttpAuthConfig {
    rules: Vec<HttpAuth>,
    schemes: Vec<&'static str>,
}

#[derive(Clone, Debug)]
struct HttpServerInfo {
    auth_enabled: bool,
    auth_schemes: Vec<&'static str>,
    inventory: Arc<RwLock<SkillInventorySummary>>,
}

#[derive(Clone, Debug, Default)]
struct SkillInventorySummary {
    skill_count: usize,
    tool_count: usize,
    resource_count: usize,
    discovery_resource_count: usize,
    discovery_tool_count: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct HttpServeLimits {
    pub max_concurrency: usize,
    pub max_request_body_bytes: usize,
}

impl Default for HttpServeLimits {
    fn default() -> Self {
        Self {
            max_concurrency: 64,
            max_request_body_bytes: 1024 * 1024,
        }
    }
}

impl HttpAuth {
    fn try_from_pair(header_name: &str, header_value: &str) -> Result<Self> {
        let header_name = header_name.parse::<HeaderName>().map_err(|e| {
            SxmcError::Other(format!("Invalid required header name '{header_name}': {e}"))
        })?;
        let header_value = header_value.parse::<HeaderValue>().map_err(|e| {
            SxmcError::Other(format!(
                "Invalid required header value for '{}': {e}",
                header_name
            ))
        })?;

        Ok(Self {
            header_name,
            header_value,
        })
    }

    fn matches(&self, headers: &HeaderMap) -> bool {
        headers
            .get(&self.header_name)
            .is_some_and(|value| value == self.header_value)
    }
}

impl HttpAuthConfig {
    fn new(required_headers: &[(String, String)], bearer_token: Option<&str>) -> Result<Self> {
        let mut rules = required_headers
            .iter()
            .map(|(name, value)| HttpAuth::try_from_pair(name, value))
            .collect::<Result<Vec<_>>>()?;
        let mut schemes = Vec::new();

        if !required_headers.is_empty() {
            schemes.push("headers");
        }

        if let Some(token) = bearer_token {
            rules.push(HttpAuth::try_from_pair(
                "Authorization",
                &format!("Bearer {token}"),
            )?);
            schemes.push("bearer");
        }

        Ok(Self { rules, schemes })
    }

    fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    fn bearer_enabled(&self) -> bool {
        self.schemes.contains(&"bearer")
    }
}

async fn require_auth(auth: Arc<HttpAuthConfig>, request: Request, next: Next) -> Response {
    if auth
        .rules
        .iter()
        .all(|required| required.matches(request.headers()))
    {
        next.run(request).await
    } else {
        let mut response = (StatusCode::UNAUTHORIZED, "Unauthorized\n").into_response();
        if auth.bearer_enabled() {
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"sxmc\""),
            );
        }
        response
    }
}

async fn root_handler() -> &'static str {
    "sxmc streamable HTTP MCP server\nEndpoint: /mcp\nHealth: /healthz\n"
}

async fn health_handler(info: Arc<HttpServerInfo>) -> Json<serde_json::Value> {
    let inventory = read_lock(&info.inventory);
    Json(serde_json::json!({
        "name": "sxmc",
        "version": env!("CARGO_PKG_VERSION"),
        "status": "ok",
        "transport": "streamable-http",
        "endpoint": "/mcp",
        "auth": {
            "enabled": info.auth_enabled,
            "schemes": info.auth_schemes,
        },
        "inventory": {
            "skills": inventory.skill_count,
            "tools": inventory.tool_count,
            "resources": inventory.resource_count,
            "discovery_resources": inventory.discovery_resource_count,
            "discovery_tools": inventory.discovery_tool_count,
        }
    }))
}

fn summarize_inputs_with_manifests(
    paths: &[PathBuf],
    discovery_snapshots: &[PathBuf],
    discovery_tool_manifests: &[PathBuf],
) -> SkillInventorySummary {
    let Ok(server) = build_server(paths, discovery_snapshots, discovery_tool_manifests) else {
        return SkillInventorySummary::default();
    };

    let skills = server.skills();
    SkillInventorySummary {
        skill_count: skills.len(),
        tool_count: skills.iter().map(|s| s.scripts.len()).sum::<usize>()
            + server.discovery_tools().len(),
        resource_count: skills.iter().map(|s| s.references.len()).sum::<usize>()
            + server.discovery_resources().len()
            + usize::from(!server.discovery_resources().is_empty()),
        discovery_resource_count: server.discovery_resources().len(),
        discovery_tool_count: server.discovery_tools().len(),
    }
}

/// Build a SkillsServer from skill search paths.
pub fn build_server(
    paths: &[PathBuf],
    discovery_snapshots: &[PathBuf],
    discovery_tool_manifests: &[PathBuf],
) -> Result<SkillsServer> {
    let skill_dirs = discovery::discover_skills(paths)?;
    let mut skills = Vec::new();

    for dir in &skill_dirs {
        let source = dir.parent().and_then(|p| p.to_str()).unwrap_or("unknown");
        match parser::parse_skill(dir, source) {
            Ok(skill) => {
                eprintln!("[sxmc] Loaded skill: {}", skill.name);
                skills.push(skill);
            }
            Err(e) => {
                eprintln!("[sxmc] Warning: failed to parse {}: {}", dir.display(), e);
            }
        }
    }

    let discovery_resources = discovery_snapshots::build_resources(discovery_snapshots)?;
    let discovery_tools = discovery_snapshots::build_generated_tools(discovery_tool_manifests)?;

    eprintln!(
        "[sxmc] Loaded {} skills with {} script tools, {} skill resources, {} discovery resources, and {} discovery tools",
        skills.len(),
        skills.iter().map(|s| s.scripts.len()).sum::<usize>(),
        skills.iter().map(|s| s.references.len()).sum::<usize>(),
        discovery_resources.len(),
        discovery_tools.len(),
    );

    Ok(SkillsServer::new_with_resources(
        skills,
        discovery_resources,
        discovery_tools,
    ))
}

/// Run the MCP server over stdio.
pub async fn serve_stdio(
    paths: &[PathBuf],
    discovery_snapshots: &[PathBuf],
    discovery_tool_manifests: &[PathBuf],
    watch: bool,
) -> Result<()> {
    let server = ReloadableSkillsServer::new(build_server(
        paths,
        discovery_snapshots,
        discovery_tool_manifests,
    )?);
    let cancellation_token = CancellationToken::new();
    if watch {
        eprintln!("[sxmc] Watch mode enabled");
        spawn_watch_task(
            Arc::new(paths.to_vec()),
            Arc::new(discovery_snapshots.to_vec()),
            Arc::new(discovery_tool_manifests.to_vec()),
            server.clone(),
            Arc::new(RwLock::new(summarize_inputs_with_manifests(
                paths,
                discovery_snapshots,
                discovery_tool_manifests,
            ))),
            cancellation_token.clone(),
        );
    }
    let transport = rmcp::transport::stdio();

    let service = rmcp::ServiceExt::serve(server, transport)
        .await
        .map_err(|e| crate::error::SxmcError::McpError(e.to_string()))?;

    service
        .waiting()
        .await
        .map_err(|e| crate::error::SxmcError::McpError(e.to_string()))?;

    cancellation_token.cancel();
    Ok(())
}

fn mcp_http_config(
    cancellation_token: CancellationToken,
    bound_ip: IpAddr,
    limits: HttpServeLimits,
) -> StreamableHttpServerConfig {
    let mut config = StreamableHttpServerConfig::default()
        .with_cancellation_token(cancellation_token)
        .with_max_request_body_bytes(limits.max_request_body_bytes);
    // Public listeners accept the proxy's forwarded Host. On loopback, keep
    // the SDK's local allowlist and include the actual address we bound.
    if !bound_ip.to_canonical().is_loopback() {
        return config.disable_allowed_hosts();
    }
    let host = bound_ip.to_string();
    if !config.allowed_hosts.contains(&host) {
        config.allowed_hosts.push(host);
    }
    config
}

fn build_http_router(
    server: ReloadableSkillsServer,
    cancellation_token: CancellationToken,
    auth: Arc<HttpAuthConfig>,
    inventory: Arc<RwLock<SkillInventorySummary>>,
    limits: HttpServeLimits,
    bound_ip: IpAddr,
) -> Router {
    let service: StreamableHttpService<ReloadableSkillsServer, LocalSessionManager> =
        StreamableHttpService::new(
            move || Ok(server.clone()),
            Default::default(),
            mcp_http_config(cancellation_token, bound_ip, limits),
        );
    let info = Arc::new(HttpServerInfo {
        auth_enabled: !auth.is_empty(),
        auth_schemes: auth.schemes.clone(),
        inventory,
    });
    let mcp_router = Router::new().nest_service("/mcp", service);
    let mcp_router = if auth.is_empty() {
        mcp_router
    } else {
        mcp_router.layer(middleware::from_fn({
            let auth = auth.clone();
            move |request, next| require_auth(auth.clone(), request, next)
        }))
    };

    Router::new()
        .route("/", get(root_handler))
        .route(
            "/healthz",
            get({
                let info = info.clone();
                move || health_handler(info.clone())
            }),
        )
        .merge(mcp_router)
        .layer(DefaultBodyLimit::max(limits.max_request_body_bytes))
        .layer(RequestBodyLimitLayer::new(limits.max_request_body_bytes))
        .layer(ConcurrencyLimitLayer::new(limits.max_concurrency))
}

/// Run the MCP server over streamable HTTP.
///
/// When `required_headers` is non-empty, every request to `/mcp` must include
/// all configured header/value pairs.
#[allow(clippy::too_many_arguments)]
pub async fn serve_http(
    paths: &[PathBuf],
    discovery_snapshots: &[PathBuf],
    discovery_tool_manifests: &[PathBuf],
    host: &str,
    port: u16,
    required_headers: &[(String, String)],
    bearer_token: Option<&str>,
    watch: bool,
    limits: HttpServeLimits,
) -> Result<()> {
    let bind_addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .map_err(|e| crate::error::SxmcError::Other(format!("Failed to bind {bind_addr}: {e}")))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| crate::error::SxmcError::Other(format!("Failed to read local addr: {e}")))?;
    let cancellation_token = CancellationToken::new();
    let auth = HttpAuthConfig::new(required_headers, bearer_token)?;
    let inventory = Arc::new(RwLock::new(summarize_inputs_with_manifests(
        paths,
        discovery_snapshots,
        discovery_tool_manifests,
    )));
    let server = ReloadableSkillsServer::new(build_server(
        paths,
        discovery_snapshots,
        discovery_tool_manifests,
    )?);
    if watch {
        eprintln!("[sxmc] Watch mode enabled");
        spawn_watch_task(
            Arc::new(paths.to_vec()),
            Arc::new(discovery_snapshots.to_vec()),
            Arc::new(discovery_tool_manifests.to_vec()),
            server.clone(),
            inventory.clone(),
            cancellation_token.clone(),
        );
    }
    let router = build_http_router(
        server,
        cancellation_token.clone(),
        Arc::new(auth),
        inventory,
        limits,
        local_addr.ip(),
    );

    eprintln!(
        "[sxmc] Streamable HTTP MCP server listening at http://{}/mcp",
        local_addr
    );
    if !required_headers.is_empty() {
        eprintln!(
            "[sxmc] Remote MCP auth enabled with {} required header(s)",
            required_headers.len()
        );
    }
    if bearer_token.is_some() {
        eprintln!("[sxmc] Bearer token auth enabled for remote MCP access");
    }
    eprintln!(
        "[sxmc] HTTP limits: max concurrency={}, max request body={} bytes",
        limits.max_concurrency, limits.max_request_body_bytes
    );

    let shutdown = cancellation_token.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        shutdown.cancel();
    });

    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            cancellation_token.cancelled_owned().await;
        })
        .await
        .map_err(|e| crate::error::SxmcError::Other(format!("HTTP server failed: {e}")))?;

    Ok(())
}

#[derive(Clone)]
struct ReloadableSkillsServer {
    inner: Arc<RwLock<SkillsServer>>,
}

impl ReloadableSkillsServer {
    fn new(server: SkillsServer) -> Self {
        Self {
            inner: Arc::new(RwLock::new(server)),
        }
    }

    fn snapshot(&self) -> SkillsServer {
        read_lock(&self.inner).clone()
    }

    fn replace(&self, server: SkillsServer) {
        *write_lock(&self.inner) = server;
    }
}

impl ServerHandler for ReloadableSkillsServer {
    fn get_info(&self) -> ServerInfo {
        self.snapshot().get_info()
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, McpError> {
        self.snapshot().list_tools(request, context).await
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, McpError> {
        self.snapshot().call_tool(request, context).await
    }

    async fn list_prompts(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListPromptsResult, McpError> {
        self.snapshot().list_prompts(request, context).await
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<GetPromptResponse, McpError> {
        self.snapshot().get_prompt(request, context).await
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourcesResult, McpError> {
        self.snapshot().list_resources(request, context).await
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ReadResourceResponse, McpError> {
        self.snapshot().read_resource(request, context).await
    }
}

fn spawn_watch_task(
    paths: Arc<Vec<PathBuf>>,
    discovery_snapshots: Arc<Vec<PathBuf>>,
    discovery_tool_manifests: Arc<Vec<PathBuf>>,
    server: ReloadableSkillsServer,
    inventory: Arc<RwLock<SkillInventorySummary>>,
    cancellation_token: CancellationToken,
) {
    tokio::spawn(async move {
        if let Err(error) = run_notify_watch_loop(
            paths.clone(),
            discovery_snapshots.clone(),
            discovery_tool_manifests.clone(),
            server.clone(),
            inventory.clone(),
            cancellation_token.clone(),
        )
        .await
        {
            eprintln!(
                "[sxmc] Watch setup fell back to polling because filesystem events failed: {}",
                error
            );
            run_poll_watch_loop(
                paths,
                discovery_snapshots,
                discovery_tool_manifests,
                server,
                inventory,
                cancellation_token,
            )
            .await;
        }
    });
}

async fn run_notify_watch_loop(
    paths: Arc<Vec<PathBuf>>,
    discovery_snapshots: Arc<Vec<PathBuf>>,
    discovery_tool_manifests: Arc<Vec<PathBuf>>,
    server: ReloadableSkillsServer,
    inventory: Arc<RwLock<SkillInventorySummary>>,
    cancellation_token: CancellationToken,
) -> Result<()> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut watcher = RecommendedWatcher::new(
        move |result| {
            let _ = tx.send(result);
        },
        NotifyConfig::default(),
    )
    .map_err(|e| SxmcError::Other(format!("failed to initialize watcher: {}", e)))?;

    let mut watched_any = false;
    for path in paths
        .iter()
        .chain(discovery_snapshots.iter())
        .chain(discovery_tool_manifests.iter())
    {
        if path.exists() {
            let mode = if path.is_dir() {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            watcher.watch(path, mode).map_err(|e| {
                SxmcError::Other(format!("failed to watch {}: {}", path.display(), e))
            })?;
            watched_any = true;
        }
    }

    if !watched_any {
        return Err(SxmcError::Other(
            "no existing skill paths were available for filesystem watching".into(),
        ));
    }

    eprintln!("[sxmc] Watching skill paths and discovery snapshots with filesystem events");

    loop {
        tokio::select! {
            _ = cancellation_token.cancelled() => break,
            maybe_event = rx.recv() => {
                let Some(result) = maybe_event else {
                    break;
                };

                match result {
                    Ok(_event) => {
                        sleep(Duration::from_millis(250)).await;
                        while rx.try_recv().is_ok() {}
                        reload_skills_from_watch(
                            paths.as_ref(),
                            discovery_snapshots.as_ref(),
                            discovery_tool_manifests.as_ref(),
                            &server,
                            &inventory,
                        );
                    }
                    Err(error) => {
                        eprintln!("[sxmc] Watch event error: {}", error);
                    }
                }
            }
        }
    }

    drop(watcher);
    Ok(())
}

async fn run_poll_watch_loop(
    paths: Arc<Vec<PathBuf>>,
    discovery_snapshots: Arc<Vec<PathBuf>>,
    discovery_tool_manifests: Arc<Vec<PathBuf>>,
    server: ReloadableSkillsServer,
    inventory: Arc<RwLock<SkillInventorySummary>>,
    cancellation_token: CancellationToken,
) {
    eprintln!("[sxmc] Polling skill paths and discovery snapshots for changes");
    let mut last_fingerprint = compute_skill_fingerprint(
        paths.as_ref(),
        discovery_snapshots.as_ref(),
        discovery_tool_manifests.as_ref(),
    );

    loop {
        tokio::select! {
            _ = cancellation_token.cancelled() => break,
            _ = sleep(Duration::from_secs(1)) => {
                let current_fingerprint =
                    compute_skill_fingerprint(
                        paths.as_ref(),
                        discovery_snapshots.as_ref(),
                        discovery_tool_manifests.as_ref(),
                    );
                if current_fingerprint == last_fingerprint {
                    continue;
                }

                last_fingerprint = current_fingerprint;
                reload_skills_from_watch(
                    paths.as_ref(),
                    discovery_snapshots.as_ref(),
                    discovery_tool_manifests.as_ref(),
                    &server,
                    &inventory,
                );
            }
        }
    }
}

fn reload_skills_from_watch(
    paths: &[PathBuf],
    discovery_snapshots: &[PathBuf],
    discovery_tool_manifests: &[PathBuf],
    server: &ReloadableSkillsServer,
    inventory: &Arc<RwLock<SkillInventorySummary>>,
) {
    let summary =
        summarize_inputs_with_manifests(paths, discovery_snapshots, discovery_tool_manifests);
    match build_server(paths, discovery_snapshots, discovery_tool_manifests) {
        Ok(next_server) => {
            server.replace(next_server);
            *write_lock(inventory) = summary;
            eprintln!("[sxmc] Reloaded skills after filesystem change");
        }
        Err(error) => {
            eprintln!("[sxmc] Watch reload failed: {}", error);
        }
    }
}

fn compute_skill_fingerprint(
    paths: &[PathBuf],
    discovery_snapshots: &[PathBuf],
    discovery_tool_manifests: &[PathBuf],
) -> u64 {
    let mut hasher = DefaultHasher::new();
    paths
        .iter()
        .chain(discovery_snapshots.iter())
        .chain(discovery_tool_manifests.iter())
        .for_each(|path| hash_path_state(path, &mut hasher));

    discovery_snapshots.iter().for_each(|path| {
        if path.is_dir() {
            hash_directory_files(path, &mut hasher);
        }
    });
    discovery_tool_manifests.iter().for_each(|path| {
        if path.is_dir() {
            hash_directory_files(path, &mut hasher);
        }
    });

    if let Ok(skill_dirs) = discovery::discover_skills(paths) {
        skill_dirs.iter().for_each(|dir| {
            hash_path_state(dir, &mut hasher);
            if let Ok(skill) = parser::parse_skill(dir, dir.to_string_lossy().as_ref()) {
                skill.assets.iter().for_each(|asset| {
                    asset.relative_path.hash(&mut hasher);
                    hash_path_state(&asset.path, &mut hasher);
                });
            } else {
                hash_path_state(&dir.join("SKILL.md"), &mut hasher);
                hash_directory_files(&dir.join("scripts"), &mut hasher);
                hash_directory_files(&dir.join("references"), &mut hasher);
            }
        });
    }

    hasher.finish()
}

fn hash_directory_files(dir: &std::path::Path, hasher: &mut DefaultHasher) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut files: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        files.sort();
        files.iter().for_each(|path| hash_path_state(path, hasher));
    } else {
        dir.hash(hasher);
    }
}

fn hash_path_state(path: &std::path::Path, hasher: &mut DefaultHasher) {
    path.hash(hasher);
    if let Ok(metadata) = std::fs::metadata(path) {
        metadata.len().hash(hasher);
        metadata.is_dir().hash(hasher);
        if let Ok(modified) = metadata.modified() {
            hash_system_time(modified, hasher);
        }
    }
}

fn hash_system_time(time: SystemTime, hasher: &mut DefaultHasher) {
    if let Ok(duration) = time.duration_since(SystemTime::UNIX_EPOCH) {
        duration.as_secs().hash(hasher);
        duration.subsec_nanos().hash(hasher);
    }
}

fn read_lock<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    match lock.read() {
        Ok(guard) => guard,
        Err(poisoned) => {
            eprintln!(
                "[sxmc] Warning: recovering from a poisoned read lock; in-memory state may be stale"
            );
            poisoned.into_inner()
        }
    }
}

fn write_lock<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    match lock.write() {
        Ok(guard) => guard,
        Err(poisoned) => {
            eprintln!(
                "[sxmc] Warning: recovering from a poisoned write lock; replacing in-memory state"
            );
            poisoned.into_inner()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{header, HeaderValue, StatusCode};
    use std::fs;
    use tempfile::TempDir;

    fn test_http_router(cancel: &CancellationToken, auth: Arc<HttpAuthConfig>) -> Router {
        http_router_for_bind(
            cancel,
            auth,
            std::net::Ipv4Addr::LOCALHOST.into(),
            HttpServeLimits::default(),
        )
    }

    fn http_router_for_bind(
        cancel: &CancellationToken,
        auth: Arc<HttpAuthConfig>,
        bound_ip: IpAddr,
        limits: HttpServeLimits,
    ) -> Router {
        let paths = vec![PathBuf::from("tests/fixtures")];
        let inventory = Arc::new(RwLock::new(summarize_inputs_with_manifests(
            &paths,
            &[],
            &[],
        )));
        let server = ReloadableSkillsServer::new(build_server(&paths, &[], &[]).unwrap());
        build_http_router(
            server,
            cancel.child_token(),
            auth,
            inventory,
            limits,
            bound_ip,
        )
    }

    async fn mcp_init_status(bound_ip: &str, host: &str, padding: usize) -> StatusCode {
        // Exercise the real router in memory without binding any public socket.
        let cancel = CancellationToken::new();
        let router = http_router_for_bind(
            &cancel,
            Arc::new(HttpAuthConfig::default()),
            bound_ip.parse().unwrap(),
            HttpServeLimits {
                max_request_body_bytes: 8 * 1024 * 1024,
                ..Default::default()
            },
        );
        let status = router_init_status(router, host, padding).await;
        cancel.cancel();
        status
    }

    pub(super) async fn router_init_status(
        router: Router,
        host: &str,
        padding: usize,
    ) -> StatusCode {
        use tower::ServiceExt;

        let mut body = serde_json::json!({
            "jsonrpc":"2.0", "id":1, "method":"initialize",
            "params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}
        }).to_string();
        body.push_str(&" ".repeat(padding));
        let request = Request::post("/mcp")
            .header(header::HOST, host)
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_LENGTH, body.len())
            .body(axum::body::Body::from(body))
            .unwrap();
        let response = tokio::time::timeout(Duration::from_secs(10), router.oneshot(request))
            .await
            .expect("MCP initialize timed out")
            .unwrap();
        response.status()
    }

    #[tokio::test]
    async fn mcp_http_config_remote_hosts() {
        for ip in ["0.0.0.0", "192.0.2.1", "::"] {
            assert_eq!(
                mcp_init_status(ip, "proxy.example:8080", 0).await,
                StatusCode::OK
            );
        }
    }

    #[tokio::test]
    async fn mcp_http_config_loopback_hosts() {
        for ip in ["127.0.0.1", "::1", "::ffff:127.0.0.1", "127.0.0.2"] {
            assert_eq!(
                mcp_init_status(ip, "proxy.example", 0).await,
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                mcp_init_status(ip, "localhost:8080", 0).await,
                StatusCode::OK
            );
        }
        assert_eq!(
            mcp_init_status("127.0.0.2", "127.0.0.2:8080", 0).await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn mcp_http_config_raised_body_limit() {
        assert_eq!(
            mcp_init_status("127.0.0.1", "localhost", 5 * 1024 * 1024).await,
            StatusCode::OK
        );
        assert_eq!(
            mcp_init_status("127.0.0.1", "localhost", 8 * 1024 * 1024).await,
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[tokio::test]
    async fn test_streamable_http_server_serves_mcp_endpoint() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cancel = CancellationToken::new();
        let router = test_http_router(&cancel, Arc::new(HttpAuthConfig::default()));

        let handle = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                let _ = axum::serve(listener, router)
                    .with_graceful_shutdown(async move {
                        cancel.cancelled_owned().await;
                    })
                    .await;
            }
        });

        let response = reqwest::Client::new()
            .post(format!("http://{addr}/mcp"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#)
            .send()
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(content_type.contains("text/event-stream"));

        cancel.cancel();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn test_streamable_http_server_supports_stateless_discovery() {
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let cancel = CancellationToken::new();
            let router = test_http_router(&cancel, Arc::new(HttpAuthConfig::default()));

            let handle = tokio::spawn({
                let cancel = cancel.clone();
                async move {
                    let _ = axum::serve(listener, router)
                        .with_graceful_shutdown(async move {
                            cancel.cancelled_owned().await;
                        })
                        .await;
                }
            });

            let response = reqwest::Client::new()
                .post(format!("http://{addr}/mcp"))
                .header("Content-Type", "application/json")
                .header("Accept", "application/json, text/event-stream")
                .header("MCP-Protocol-Version", "2026-07-28")
                .header("Mcp-Method", "server/discover")
                .json(&serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "server/discover",
                    "params": {"_meta": {
                        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                        "io.modelcontextprotocol/clientCapabilities": {},
                        "io.modelcontextprotocol/clientInfo": {"name":"test","version":"1.0"}
                    }}
                }))
                .send()
                .await
                .unwrap();

            let status = response.status();
            let has_session = response.headers().get("mcp-session-id").is_some();
            let body = response.text().await.unwrap();
            assert_eq!(status, StatusCode::OK, "unexpected response: {body}");
            assert!(!has_session);
            assert!(body.contains("2026-07-28"));
            assert!(body.contains("resultType"));

            cancel.cancel();
            handle.await.unwrap();
        })
        .await
        .expect("MCP handshake and shutdown timed out");
    }

    async fn assert_stdio_protocol_era(mode: rmcp::ClientLifecycleMode, modern: bool) {
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            use rmcp::{ClientServiceExt, ServiceExt};

            let server = ReloadableSkillsServer::new(
                build_server(&[PathBuf::from("tests/fixtures")], &[], &[]).unwrap(),
            );
            let (server_transport, client_transport) = tokio::io::duplex(8192);
            let server_task = tokio::spawn(async move {
                server
                    .serve(server_transport)
                    .await
                    .expect("server should negotiate one MCP era")
            });
            let client =
                ().serve_with_lifecycle(client_transport, mode)
                    .await
                    .expect("client should negotiate MCP lifecycle");
            let peer = client.peer_info().expect("server information");
            if modern {
                assert_eq!(
                    peer.protocol_version,
                    rmcp::model::ProtocolVersion::V_2026_07_28
                );
            } else {
                assert!(peer.protocol_version < rmcp::model::ProtocolVersion::V_2026_07_28);
            }
            assert!(client
                .list_tools(None)
                .await
                .unwrap()
                .tools
                .iter()
                .any(|tool| tool.name == "get_available_skills"));

            client.cancel().await.unwrap();
            let server = server_task.await.unwrap();
            server.cancel().await.unwrap();
        })
        .await
        .expect("MCP handshake and shutdown timed out");
    }

    #[tokio::test]
    async fn test_stdio_server_supports_stateless_discovery() {
        assert_stdio_protocol_era(
            rmcp::ClientLifecycleMode::Discover {
                preferred_versions: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
            },
            true,
        )
        .await;
    }

    #[tokio::test]
    async fn test_stdio_server_preserves_legacy_initialize() {
        assert_stdio_protocol_era(rmcp::ClientLifecycleMode::Initialize, false).await;
    }

    #[tokio::test]
    async fn test_streamable_http_server_requires_auth_header() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cancel = CancellationToken::new();
        let router = test_http_router(
            &cancel,
            Arc::new(HttpAuthConfig::new(&[], Some("test-token")).unwrap()),
        );

        let handle = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                let _ = axum::serve(listener, router)
                    .with_graceful_shutdown(async move {
                        cancel.cancelled_owned().await;
                    })
                    .await;
            }
        });

        let client = reqwest::Client::new();
        let unauthorized = client
            .post(format!("http://{addr}/mcp"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            unauthorized
                .headers()
                .get(header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok()),
            Some("Bearer realm=\"sxmc\"")
        );

        let authorized = client
            .post(format!("http://{addr}/mcp"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("Authorization", HeaderValue::from_static("Bearer test-token"))
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(authorized.status(), StatusCode::OK);

        cancel.cancel();
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn test_health_endpoint_reports_auth_modes() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cancel = CancellationToken::new();
        let router = test_http_router(
            &cancel,
            Arc::new(
                HttpAuthConfig::new(
                    &[("X-API-Key".to_string(), "abc123".to_string())],
                    Some("test-token"),
                )
                .unwrap(),
            ),
        );

        let handle = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                let _ = axum::serve(listener, router)
                    .with_graceful_shutdown(async move {
                        cancel.cancelled_owned().await;
                    })
                    .await;
            }
        });

        let response = reqwest::get(format!("http://{addr}/healthz"))
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();

        assert_eq!(response["status"], "ok");
        assert_eq!(response["endpoint"], "/mcp");
        assert_eq!(response["auth"]["enabled"], true);
        assert_eq!(
            response["auth"]["schemes"],
            serde_json::json!(["headers", "bearer"])
        );
        assert_eq!(response["inventory"]["skills"], 4);
        assert_eq!(response["inventory"]["tools"], 1);
        assert_eq!(response["inventory"]["resources"], 1);

        cancel.cancel();
        handle.await.unwrap();
    }

    #[test]
    fn test_compute_skill_fingerprint_changes_when_skill_body_changes() {
        let temp = TempDir::new().unwrap();
        let skill_dir = temp.path().join("watched-skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: watched-skill\ndescription: test\n---\nHello\n",
        )
        .unwrap();

        let paths = vec![temp.path().to_path_buf()];
        let before = compute_skill_fingerprint(&paths, &[], &[]);
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: watched-skill\ndescription: test\n---\nHello again\n",
        )
        .unwrap();
        let after = compute_skill_fingerprint(&paths, &[], &[]);

        assert_ne!(before, after);
    }

    #[test]
    fn test_compute_skill_fingerprint_changes_when_nested_script_changes() {
        let temp = TempDir::new().unwrap();
        let skill_dir = temp.path().join("watched-skill");
        fs::create_dir_all(skill_dir.join("scripts/nested")).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: watched-skill\ndescription: test\n---\nHello\n",
        )
        .unwrap();
        fs::write(
            skill_dir.join("scripts/nested/check.sh"),
            "#!/bin/bash\necho first\n",
        )
        .unwrap();

        let paths = vec![temp.path().to_path_buf()];
        let before = compute_skill_fingerprint(&paths, &[], &[]);
        fs::write(
            skill_dir.join("scripts/nested/check.sh"),
            "#!/bin/bash\necho second\n",
        )
        .unwrap();
        let after = compute_skill_fingerprint(&paths, &[], &[]);

        assert_ne!(before, after);
    }

    #[test]
    fn test_compute_skill_fingerprint_changes_when_nested_reference_changes() {
        let temp = TempDir::new().unwrap();
        let skill_dir = temp.path().join("watched-skill");
        fs::create_dir_all(skill_dir.join("references/guides")).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: watched-skill\ndescription: test\n---\nHello\n",
        )
        .unwrap();
        fs::write(skill_dir.join("references/guides/guide.md"), "# First\n").unwrap();

        let paths = vec![temp.path().to_path_buf()];
        let before = compute_skill_fingerprint(&paths, &[], &[]);
        fs::write(skill_dir.join("references/guides/guide.md"), "# Second\n").unwrap();
        let after = compute_skill_fingerprint(&paths, &[], &[]);

        assert_ne!(before, after);
    }
}
