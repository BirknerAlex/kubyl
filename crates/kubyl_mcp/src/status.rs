//! The status bar item: the MCP server is running (green dot), served by another Kubyl
//! instance or turned off ("MCP off", grey), failed to start ("MCP failed to start", yellow, the
//! reason on hover) or a change waits for the user (yellow).

use gpui::{AnyView, App, AppContext as _, Context, IntoElement, Render, Window, div, prelude::*};
use kubyl_core::{StatusBarItem, StatusBarPosition};
use kubyl_mcp_core::hub::ServerState;
use kubyl_ui::{ActiveColors as _, Icon, IconName, StatusDot, h_flex, u};

use crate::service::McpService;

pub struct McpStatusItem;

impl StatusBarItem for McpStatusItem {
    fn id(&self) -> &'static str {
        "mcp"
    }

    fn position(&self) -> StatusBarPosition {
        StatusBarPosition::Right
    }

    fn order(&self) -> i32 {
        -10
    }

    fn build(&self, _: &mut Window, cx: &mut App) -> AnyView {
        cx.new(McpStatusView::new).into()
    }
}

struct McpStatusView;

impl McpStatusView {
    fn new(cx: &mut Context<Self>) -> Self {
        if let Some(service) = McpService::global(cx) {
            cx.observe(&service, |_, _, cx| cx.notify()).detach();
        }
        Self
    }
}

impl Render for McpStatusView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let Some(service) = McpService::global(cx) else {
            return div().into_any_element();
        };
        let service = service.read(cx);
        let mut tooltip: Option<String> = None;
        let (label, color, dot) = if !service.pending().is_empty() {
            (
                "MCP: change waiting".to_string(),
                colors.yellow,
                colors.yellow,
            )
        } else {
            match service.state() {
                ServerState::Starting => return div().into_any_element(),
                // Turned off by choice: quiet grey, nothing to fix.
                ServerState::Off => ("MCP off".to_string(), colors.text_dim, colors.text_dim),
                ServerState::Running { port } => {
                    (format!("MCP :{port}"), colors.text_muted, colors.green)
                }
                ServerState::Standby { port } => {
                    (format!("MCP :{port}"), colors.text_dim, colors.text_dim)
                }
                // An optional integration: amber, not the red of a cluster problem.
                ServerState::Failed(reason) => {
                    tooltip = Some(reason.clone());
                    (
                        "MCP failed to start".to_string(),
                        colors.text_muted,
                        colors.yellow,
                    )
                }
            }
        };
        h_flex()
            .id("mcp-status")
            .gap(u(4.0))
            .px(u(6.0))
            .cursor_pointer()
            .hover(|this| this.bg(colors.hover))
            .on_click(|_, window, cx| crate::open_status(window, cx))
            .child(Icon::new(IconName::Server).size(12.0).color(color))
            .child(div().text_size(u(11.5)).text_color(color).child(label))
            .child(StatusDot::new(dot))
            .when_some(tooltip, |this, reason| {
                this.tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(reason.clone()).build(window, cx)
                })
            })
            .into_any_element()
    }
}
