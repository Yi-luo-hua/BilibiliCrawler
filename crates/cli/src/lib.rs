//! `bilibili_crawler_cli`: Unified native Rust CLI and stdio MCP JSON-RPC 2.0 server
//! replacing `bilibili_crawler/agent.py` and `bilibili_crawler/mcp_server.py`.

pub mod cli;
pub mod doctor;
pub mod logging;
pub mod mcp;
pub mod recovery;

use std::time::Duration;

use bilibili_crawler_core::config::{ApiEndpoints, ClientConfig};
use bilibili_crawler_core::{BilibiliApi, CallerPolicy, ErrorCode, ServiceError};
use bilibili_crawler_service::AgentService;
use url::Url;

/// Package version matching the workspace release version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Public CLI program and MCP server name.
pub const PROGRAM_NAME: &str = "bilibili-crawler";

/// Loopback-only Bilibili API base URL override for automated E2E testing.
pub const ENV_API_BASE_URL: &str = "BILIBILI_API_BASE_URL";

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

fn build_api_from_env() -> Result<Option<BilibiliApi>, ServiceError> {
    let Ok(raw) = std::env::var(ENV_API_BASE_URL) else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = Url::parse(trimmed).map_err(|_| {
        ServiceError::new(
            ErrorCode::InvalidInput,
            "BILIBILI_API_BASE_URL 必须是有效的本机 HTTP(S) 回环地址",
        )
    })?;
    let host = parsed.host_str().unwrap_or("");
    if !matches!(parsed.scheme(), "http" | "https") || !is_loopback_host(host) {
        return Err(ServiceError::new(
            ErrorCode::InvalidInput,
            "BILIBILI_API_BASE_URL 仅允许指向本机回环地址",
        ));
    }
    let cfg = ClientConfig {
        endpoints: ApiEndpoints::with_base_url(trimmed),
        delay_min: Duration::ZERO,
        delay_default: Duration::ZERO,
        delay_max: Duration::ZERO,
        retry_base_backoff: Duration::from_millis(10),
        ..ClientConfig::default()
    };
    let api = BilibiliApi::with_config(cfg, None).map_err(|err| {
        ServiceError::new(ErrorCode::CrawlFailed, format!("初始化 HTTP 客户端失败: {err}"))
    })?;
    Ok(Some(api))
}

/// Construct the default headless `AgentService` for CLI and MCP commands.
pub fn build_default_service(cookie: &str) -> Result<AgentService, ServiceError> {
    let mut builder = AgentService::builder()
        .cookie(cookie)
        .policy(CallerPolicy::agent());
    if let Some(api) = build_api_from_env()? {
        builder = builder.own_api(api);
    }
    builder.build()
}
