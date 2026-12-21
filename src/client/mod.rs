//! Client adapters for MCP servers and API surfaces.
//!
//! Use this module when you want to connect to:
//!
//! - stdio MCP servers via [`crate::client::mcp_stdio`]
//! - streamable HTTP MCP servers via [`crate::client::mcp_http`]
//! - OpenAPI sources via [`crate::client::openapi`]
//! - GraphQL endpoints via [`crate::client::graphql`]
//! - auto-detected API sources via [`crate::client::api`]
//! - local SQLite schema sources via [`crate::client::database`]
//! - local codebase manifests and task runners via [`crate::client::codebase`]
//! - saved HAR captures via [`crate::client::traffic`]

use rmcp::model::{CallToolRequestParams, ProtocolVersion};
use rmcp::ClientLifecycleMode;

pub mod api;
pub mod codebase;
pub mod commands;
pub mod database;
pub mod graphql;
pub mod mcp_http;
pub mod mcp_stdio;
pub mod openapi;
pub mod traffic;

pub(crate) fn mcp_client_lifecycle() -> crate::error::Result<ClientLifecycleMode> {
    // Older servers can terminate immediately on a discovery probe. Never restart
    // a user's subprocess to retry negotiation.
    match std::env::var("SXMC_MCP_LIFECYCLE").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("initialize") => {
            Ok(ClientLifecycleMode::Initialize)
        }
        Ok("auto") => Ok(ClientLifecycleMode::Auto {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            legacy_version: Some(ProtocolVersion::V_2025_11_25),
        }),
        _ => Err(crate::error::SxmcError::Other(
            "SXMC_MCP_LIFECYCLE must be initialize or auto".into(),
        )),
    }
}

pub(crate) fn build_call_tool_params(
    name: &str,
    arguments: serde_json::Map<String, serde_json::Value>,
) -> CallToolRequestParams {
    let mut params = CallToolRequestParams::new(name.to_string());
    // Some MCP servers validate `arguments` as an object even for zero-arg tools.
    // Always sending `{}` keeps those tool calls interoperable.
    params.arguments = Some(arguments);
    params
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Map, Value};

    use super::build_call_tool_params;

    #[test]
    fn call_tool_params_include_empty_object_for_zero_arg_tools() {
        let params = build_call_tool_params("read_graph", Map::new());
        assert_eq!(params.arguments, Some(Map::new()));
    }

    #[test]
    fn call_tool_params_preserve_explicit_arguments() {
        let mut arguments = Map::new();
        arguments.insert("a".into(), json!(2));
        arguments.insert("b".into(), Value::String("three".into()));

        let params = build_call_tool_params("get-sum", arguments.clone());
        assert_eq!(params.arguments, Some(arguments));
    }
}
