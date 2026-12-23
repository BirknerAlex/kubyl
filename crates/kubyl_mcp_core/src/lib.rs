//! Kubyl's MCP server without the UI.
//!
//! - [`server`]: the loopback HTTP server (MCP's streamable HTTP, JSON answers), its bearer
//!   token and the `kubyl mcp-bridge` stdio relay.
//! - [`tools`]: the read tools. [`changes`]: the change tools, which only propose; the user
//!   approves through an [`approval::Approver`].
//! - [`exec`]: `exec_in_pod` and the in-cluster DNS and connectivity checks.
//! - [`fixes`]: the small fixing tools (rollback, cordon, remove a Pod, CronJobs).
//! - [`handler`]: [`handler::ToolsHandler`] puts the tools behind a server, for one cluster (an
//!   agent thread) or for all of them (outside clients).
//! - [`routeflow`]: `route_flow`, the graph from the client to the Pods.
//! - [`inspect`]: the diagnosing tools (`diagnose_pod`, `related_resources`, rollouts, nodes).
//! - [`net`]: `http_request` and `list_ports`, HTTP to anything a port-forward reaches.
//! - [`gitops`]: Flux and Argo CD for agents (status; reconcile, refresh and sync).
//! - [`helm`]: Helm releases for agents (history, values, diff; rollback and upgrade).
//! - [`hub`]: [`hub::McpHub`], the server outside clients such as Claude Code connect to
//!   (on by default, port 7421), as a service on `kubyl_base::Host`.
//! - [`settings`]: the `"mcp"` section of settings.json.
//!
//! Nothing here depends on GPUI; `kubyl_mcp` wires it into the app.

pub mod approval;
pub mod appsettings;
pub mod changes;
pub mod exec;
pub mod fixes;
pub mod gitops;
pub mod handler;
pub mod helm;
pub mod hub;
pub mod inspect;
pub mod net;
pub mod routeflow;
pub mod rpc;
pub mod server;
pub mod settings;
pub mod tools;
