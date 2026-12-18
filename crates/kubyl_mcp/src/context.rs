//! What the tools of a cluster can reach right now, read from the app's services.

use std::sync::Arc;

use futures::StreamExt as _;
use gpui::{App, Global};
use kubyl_alerts::AlertsService;
use kubyl_alerts::model::Alert;
use kubyl_core::{ActiveContext, ClusterId};
use kubyl_kube::ConnectionManager;
use kubyl_mcp_core::appsettings::{ChannelSettings, SettingsRequest};
use kubyl_mcp_core::helm::HelmAccess;
use kubyl_mcp_core::tools::{AlertSummary, ToolContext};
use kubyl_metrics::MetricsService;
use kubyl_portforward::manager::PortForwardManager;
use kubyl_resources::ResourceSelection;
use kubyl_settings::Settings;
use kubyl_terminal_core::settings::TerminalSettings;

fn alert_summary(alert: &Alert) -> AlertSummary {
    AlertSummary {
        name: alert.name.clone(),
        severity: alert.severity.label().to_string(),
        state: alert.state.label().to_string(),
        since: alert.since(),
        summary: alert.summary().to_string(),
        labels: alert.labels.clone(),
    }
}

/// How the tools reach the app's settings: requests go to the main thread, which owns them.
struct SettingsLink(ChannelSettings);

impl Global for SettingsLink {}

/// Answers the tools' requests for settings (`get_settings`, `set_setting`) on the main thread.
pub fn serve_settings(cx: &mut App) {
    if cx.has_global::<SettingsLink>() || !cx.has_global::<Settings>() {
        return;
    }
    let (link, mut inbox) = kubyl_mcp_core::appsettings::channel();
    cx.set_global(SettingsLink(link));
    cx.spawn(async move |cx| {
        while let Some(request) = inbox.next().await {
            cx.update(|cx| match request {
                SettingsRequest::Catalog { reply } => {
                    reply.send(Settings::catalog(cx)).ok();
                }
                SettingsRequest::Set {
                    path,
                    value,
                    expected,
                    reply,
                } => change_setting(cx, &path, value, &expected, reply),
            });
        }
    })
    .detach();
}

/// Saves a setting an agent changed, if it still has the value the user approved a change of;
/// answers once settings.json is written.
fn change_setting(
    cx: &mut App,
    path: &[String],
    value: Option<serde_json::Value>,
    expected: &serde_json::Value,
    reply: futures::channel::oneshot::Sender<Result<(), String>>,
) {
    let current = Settings::catalog(cx)
        .iter()
        .flat_map(|page| page.groups.iter().flat_map(|g| g.items.iter()))
        .find(|item| item.path == path)
        .map(|item| item.value.clone());
    if current.as_ref().is_some_and(|c| c != expected) {
        reply
            .send(Err(
                "It was changed while the approval was open; nothing was saved. Ask again.".into(),
            ))
            .ok();
        return;
    }
    match Settings::set_value_saved(cx, path, value) {
        Ok(saved) => cx
            .spawn(async move |_| {
                reply.send(saved.await).ok();
            })
            .detach(),
        Err(message) => {
            reply.send(Err(message)).ok();
        }
    }
}

/// What `cluster`'s tools can reach right now.
pub fn tool_context(cluster: &ClusterId, cx: &App) -> ToolContext {
    let Some(manager) = ConnectionManager::try_global(cx) else {
        return ToolContext::default();
    };
    let manager = manager.read(cx);
    let selection = ResourceSelection::global(cx)
        .primary()
        .filter(|s| &s.target.cluster == cluster);
    let active = ActiveContext::global(cx);
    let is_active = active.cluster.as_ref().is_some_and(|c| &c.id == cluster);
    let namespace = is_active
        .then(|| active.namespace.as_ref().map(|n| n.to_string()))
        .flatten();
    let prometheus = MetricsService::global(cx).and_then(|m| m.read(cx).prometheus(cluster));
    let alerts = AlertsService::global(cx).and_then(|service| {
        let service = service.read(cx);
        let state = service.cluster(cluster, kubyl_alerts::service::Pace::Background)?;
        Some(Arc::new(state.alerts.iter().map(alert_summary).collect()))
    });
    ToolContext {
        cluster: Some(cluster.clone()),
        cluster_name: manager.display_name(cluster).to_string(),
        client: manager.client(cluster),
        discovery: manager.discovery(cluster),
        caps: manager.caps(cluster),
        namespace,
        selection: selection.map(|s| s.target.clone()),
        selection_kind: selection.map(|s| s.kind.clone()),
        prometheus,
        alerts,
        max_output: 0,
        log_lines: 0,
        active: is_active,
        status: manager.state(cluster).label(),
        reach: Some(PortForwardManager::app_reach(cx)),
        settings: cx.try_global::<SettingsLink>().map(|link| {
            Arc::new(link.0.clone()) as Arc<dyn kubyl_mcp_core::appsettings::SettingsAccess>
        }),
        debug_image: if cx.has_global::<Settings>() {
            Settings::get::<TerminalSettings>(cx).debug_image.clone()
        } else {
            String::new()
        },
        helm: kubyl_helm::cli::HelmCli::info(cx).map(|info| {
            Arc::new(HelmAccess {
                info,
                target: kubyl_helm::cli::target(cluster, cx),
            })
        }),
    }
}

/// The contexts of every cluster the user didn't hide, for the outside MCP server.
pub fn all_tool_contexts(cx: &App) -> Vec<ToolContext> {
    let Some(manager) = ConnectionManager::try_global(cx) else {
        return Vec::new();
    };
    let ids: Vec<ClusterId> = manager.read(cx).contexts().map(|c| c.id.clone()).collect();
    ids.iter().map(|id| tool_context(id, cx)).collect()
}

#[cfg(test)]
mod tests {
    use kubyl_mcp_core::appsettings::SettingsAccess as _;
    use kubyl_mcp_core::settings::McpSettings;

    use super::*;

    #[gpui::test]
    async fn the_tools_read_and_change_the_apps_settings_on_the_main_thread(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let link = cx.update(|cx| {
            kubyl_settings::init_with_dir(cx, dir.path());
            Settings::register::<McpSettings>(cx);
            serve_settings(cx);
            cx.try_global::<SettingsLink>()
                .map(|link| link.0.clone())
                .expect("the link is installed")
        });

        let pages = link.catalog().await.unwrap();
        let mcp = pages
            .iter()
            .find(|p| p.key.as_deref() == Some("mcp"))
            .expect("the mcp section");
        assert!(
            mcp.groups
                .iter()
                .flat_map(|g| &g.items)
                .any(|i| i.key() == "mcp.max_tool_output_kib")
        );

        let path = vec!["mcp".to_string(), "max_tool_output_kib".to_string()];
        let before = mcp
            .groups
            .iter()
            .flat_map(|g| &g.items)
            .find(|i| i.key() == "mcp.max_tool_output_kib")
            .map(|i| i.value.clone())
            .unwrap();
        // A change of a value that moved since it was approved is refused.
        let stale = link
            .set(
                path.clone(),
                Some(serde_json::json!(999)),
                serde_json::json!(-1),
            )
            .await;
        assert!(stale.is_err());
        link.set(path.clone(), Some(serde_json::json!(128)), before)
            .await
            .unwrap();
        assert_eq!(
            cx.update(|cx| Settings::get::<McpSettings>(cx).max_tool_output_kib),
            128
        );

        // A value its section can't parse is refused, and nothing changes.
        let refused = link
            .set(
                path.clone(),
                Some(serde_json::json!("lots")),
                serde_json::json!(128),
            )
            .await;
        assert!(refused.is_err());
        assert_eq!(
            cx.update(|cx| Settings::get::<McpSettings>(cx).max_tool_output_kib),
            128
        );

        // Reset: back to the default.
        link.set(path, None, serde_json::json!(128)).await.unwrap();
        assert_eq!(
            cx.update(|cx| Settings::get::<McpSettings>(cx).max_tool_output_kib),
            McpSettings::default().max_tool_output_kib
        );
    }
}
