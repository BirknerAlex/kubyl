//! Rendering of the YAML editor (board 3): toolbar, live-change banner, the editor with its
//! gutter markers, code lenses and inline diagnostics, the bottom panel and the schema sidebar.

use gpui::{
    AnyElement, Bounds, Context, DispatchPhase, ExternalPaths, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels,
    SharedString, StatefulInteractiveElement as _, Styled as _, TextAlign, TextRun, Window, canvas,
    div, fill, point, prelude::FluentBuilder as _, px, size,
};
use gpui_component::input::{Editor, Input};
use kubyl_core::actions::OpenView;
use kubyl_core::{ChromeRegistry, Tone, ViewKind, ViewRequest};
use kubyl_settings::Settings;
use kubyl_ui::{
    ActiveColors, Button, Chip, Colors, EmptyState, Icon, IconButton, IconName, PanelHeader, Pill,
    ProdBadge, Section, Segment, Segmented, Toggle, fonts, h_flex, sizes, switch_row, u, v_flex,
};

use crate::apply::Outcome;
use crate::diff::{self, LineDiff, Marker, Tag};
use crate::parse::{self, Path};
use crate::schema::Schema;
use crate::settings::YamlSettings;
use crate::templates::TEMPLATES;
use crate::validate::{Severity, Source};
use crate::view::{
    Apply, CONTEXT, DryRun, LoadState, NextProblem, PanelTab, Revert, ShowDiff, ShowHistory,
    ShowProblems, ShowTemplates, ToggleManagedFields, TogglePanel, ToggleSecrets, ToggleSideBySide,
    YamlEditor,
};

const PANEL_HEIGHT: f32 = 188.0;
const SIDEBAR_WIDTH: f32 = 320.0;
const MAX_OUTLINE_ROWS: usize = 240;
/// Related objects listed in the sidebar card; the rest are counted.
const MAX_RELATED_ROWS: usize = 6;

impl gpui::Render for YamlEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let editor_area = self.render_editor_area(window, cx);
        let mut center = v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .min_h_0()
            .child(self.render_toolbar(cx));
        if let Some(banner) = self.render_banner(cx) {
            center = center.child(banner);
        }
        center = center.child(editor_area);
        if self.panel_open {
            center = center.child(self.render_panel(cx));
        }
        center = center.child(self.render_apply_bar(cx));
        v_flex()
            .key_context(CONTEXT)
            .track_focus(self.root_focus())
            .size_full()
            .bg(colors.background)
            .text_color(colors.text)
            .on_action(cx.listener(|this, _: &Apply, window, cx| this.run(false, window, cx)))
            .on_action(cx.listener(|this, _: &DryRun, window, cx| this.run(true, window, cx)))
            .on_action(cx.listener(|this, _: &ShowDiff, _, cx| this.show_tab(PanelTab::Diff, cx)))
            .on_action(
                cx.listener(|this, _: &ShowProblems, _, cx| this.show_tab(PanelTab::Problems, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ShowHistory, _, cx| this.show_tab(PanelTab::History, cx)),
            )
            .on_action(cx.listener(|this, _: &TogglePanel, _, cx| {
                this.panel_open = !this.panel_open;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Revert, window, cx| this.revert(window, cx)))
            .on_action(
                cx.listener(|this, _: &ToggleSecrets, window, cx| this.toggle_secrets(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleManagedFields, window, cx| {
                this.toggle_managed_fields(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &NextProblem, window, cx| this.next_problem(window, cx)),
            )
            .on_action(cx.listener(|_, _: &ToggleSideBySide, _, cx| {
                Settings::update::<YamlSettings>(cx, |s| {
                    s.side_by_side_diff = !s.side_by_side_diff
                });
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ShowTemplates, _, cx| {
                if this.is_new() {
                    this.picker_open = true;
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.load_files(paths.paths().to_vec(), window, cx)
            }))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(center)
                    .child(self.render_sidebar(cx)),
            )
    }
}

impl YamlEditor {
    fn show_tab(&mut self, tab: PanelTab, cx: &mut Context<Self>) {
        self.panel_tab = tab;
        self.panel_open = true;
        cx.notify();
    }

    // ----- View bar -----

    /// The slim bar above the editor: Edit/Diff/Problems/History, the target cluster and
    /// namespace, and the new-resource templates. The shell's toolbar has the title.
    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let caps = self.caps(cx);
        let problems = self.all_problems().len();
        let open_tab = self.panel_open.then_some(self.panel_tab);
        let segment = |id: &'static str,
                       icon: IconName,
                       label: &'static str,
                       on: bool,
                       cx: &mut Context<Self>| {
            Segment::new(id, label)
                .icon(icon)
                .selected(on)
                .on_click(cx.listener(move |this, _, _, cx| {
                    match id {
                        "seg-edit" => this.panel_open = false,
                        "seg-diff" => this.show_tab(PanelTab::Diff, cx),
                        "seg-problems" => this.show_tab(PanelTab::Problems, cx),
                        _ => this.show_tab(PanelTab::History, cx),
                    }
                    cx.notify();
                }))
        };
        let segmented = Segmented::new()
            .child(segment(
                "seg-edit",
                IconName::File,
                "Edit",
                open_tab.is_none(),
                cx,
            ))
            .child(segment(
                "seg-diff",
                IconName::Diff,
                "Diff",
                open_tab == Some(PanelTab::Diff),
                cx,
            ))
            .child(
                segment(
                    "seg-problems",
                    IconName::CircleX,
                    "Problems",
                    open_tab == Some(PanelTab::Problems),
                    cx,
                )
                .when(problems > 0, |this| {
                    this.count(problems.to_string())
                        .count_tone(kubyl_core::Tone::Bad)
                }),
            )
            .child(segment(
                "seg-history",
                IconName::Clock,
                "History",
                open_tab == Some(PanelTab::History),
                cx,
            ));

        // The target cluster and namespace, explicit (avoids "applied to the wrong cluster").
        let cluster_color = self
            .cluster
            .as_ref()
            .and_then(|id| {
                kubyl_kube::ConnectionManager::try_global(cx).map(|m| m.read(cx).color(id, cx))
            })
            .unwrap_or(colors.text_faint);
        let mut target_label = self.cluster_name(cx).to_string();
        if let Some(ns) = self.target_namespace() {
            target_label.push_str(&format!(" · {ns}"));
        }
        let target = h_flex()
            .flex_shrink(1.)
            .min_w_0()
            .overflow_hidden()
            .gap(u(6.0))
            .child(Chip::new(target_label).dot(cluster_color))
            .when(caps.production, |this| this.child(ProdBadge))
            .when(caps.read_only, |this| {
                this.child(Chip::new("read-only").icon(IconName::Lock))
            });
        let title = match (&self.object, &self.gvk) {
            (None, Some(gvk)) => Some(format!("New {}", gvk.kind)),
            (None, None) => Some("New resource".to_string()),
            _ => None,
        };

        h_flex()
            .h(u(sizes::TOOLBAR))
            .flex_none()
            .px(u(12.0))
            .gap(u(10.0))
            .child(segmented)
            .when_some(title, |this, title| {
                this.child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
            })
            .child(div().flex_1())
            .when_some(self.busy, |this, label| {
                this.child(
                    div()
                        .flex_none()
                        .text_size(u(12.0))
                        .text_color(colors.text_faint)
                        .child(label),
                )
            })
            .child(target)
            .when(self.is_new(), |this| {
                this.child(
                    Button::new("templates")
                        .ghost()
                        .icon(IconName::FilePlus)
                        .label("Templates")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.picker_open = true;
                            cx.notify();
                        })),
                )
            })
    }

    // ----- Apply bar -----

    /// The bar under the editor: what changed, the schema in use, Discard, Dry run and Apply.
    fn render_apply_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let schema_found = self
            .gvk
            .clone()
            .map(|gvk| self.schema_lookup(&gvk, cx).is_some());
        let caps = self.caps(cx);
        let busy = self.busy.is_some();
        let (mut modified, mut added) = (0, 0);
        for (_, marker) in &self.diff.markers {
            match marker {
                Marker::Modified => modified += 1,
                Marker::Added => added += 1,
                Marker::Removed => {}
            }
        }
        let removed = self.diff.removed;
        let problems = self.all_problems();
        let errors = problems
            .iter()
            .filter(|p| p.severity == Severity::Error)
            .count();
        let warnings = problems.len() - errors;
        let count = |color: Hsla, label: String| {
            h_flex()
                .flex_none()
                .gap(u(6.0))
                .child(div().size(u(8.0)).rounded(u(2.0)).bg(color))
                .child(label)
        };
        let mut changes = h_flex()
            .flex_none()
            .gap(u(14.0))
            .text_size(u(12.0))
            .text_color(colors.text_muted);
        if self.is_new() {
            let docs = parse::parse(&self.text(cx)).roots().count();
            changes = changes.child(count(
                colors.accent,
                format!("{docs} document{}", if docs == 1 { "" } else { "s" }),
            ));
        } else if self.diff.is_empty() {
            // The open Diff panel says it already.
            let diff_shown = self.panel_open && self.panel_tab == PanelTab::Diff;
            if !diff_shown {
                changes = changes.child(
                    div()
                        .text_color(colors.text_faint)
                        .child("No changes vs live"),
                );
            }
        } else {
            if modified > 0 {
                changes = changes.child(count(colors.accent, format!("{modified} changed")));
            }
            if added > 0 {
                changes = changes.child(count(colors.green, format!("{added} added")));
            }
            if removed > 0 {
                changes = changes.child(count(colors.red, format!("{removed} removed")));
            }
        }
        let problem_link = |id: &'static str, icon: IconName, color: Hsla, label: String| {
            h_flex()
                .id(id)
                .flex_none()
                .gap(u(5.0))
                .cursor_pointer()
                .hover(|s| s.text_color(colors.text))
                .child(Icon::new(icon).size(12.0).color(color))
                .child(label)
        };
        if errors > 0 {
            changes = changes.child(
                problem_link(
                    "bar-errors",
                    IconName::X,
                    colors.red,
                    format!("{errors} error{}", if errors == 1 { "" } else { "s" }),
                )
                .on_click(cx.listener(|this, _, _, cx| this.show_tab(PanelTab::Problems, cx))),
            );
        }
        if warnings > 0 {
            changes = changes.child(
                problem_link(
                    "bar-warnings",
                    IconName::TriangleAlert,
                    colors.yellow,
                    format!("{warnings} warning{}", if warnings == 1 { "" } else { "s" }),
                )
                .on_click(cx.listener(|this, _, _, cx| this.show_tab(PanelTab::Problems, cx))),
            );
        }

        let schema = self.gvk.as_ref().map(|gvk| {
            let source = match schema_found {
                Some(true) if crate::schema::is_builtin_group(&gvk.group) => "built-in",
                Some(true) => "from CRD",
                _ if self.cluster.is_some() => "loading",
                _ => "none",
            };
            h_flex()
                .flex_shrink(1.)
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .gap(u(4.0))
                .text_size(u(12.0))
                .text_color(colors.text_faint)
                .child("Schema:")
                .child(
                    div()
                        .font_family(fonts::MONO)
                        .text_size(u(11.5))
                        .child(format!("{}/{}", gvk.api_version(), gvk.kind)),
                )
                .child(source)
        });

        let weak = self.weak();
        let weak_dry = weak.clone();
        let dirty = !self.diff.is_empty() || self.pending.is_some();
        // Nothing to apply until the buffer differs from live (a new or deleted object always
        // has something to create).
        let has_changes = self.is_new() || dirty || self.state == LoadState::Gone;
        let apply_disabled = busy || caps.read_only || !has_changes;
        h_flex()
            .h(u(48.0))
            .flex_none()
            .pl(u(12.0))
            .pr(u(14.0))
            .gap(u(10.0))
            .border_t_1()
            .border_color(colors.border_variant)
            .child(changes)
            .child(div().flex_1())
            .children(schema)
            .when(!self.is_new(), |this| {
                this.child(
                    Button::new("revert")
                        .ghost()
                        .label("Discard")
                        .disabled(!dirty)
                        .on_click(cx.listener(|this, _, window, cx| this.revert(window, cx))),
                )
            })
            .child(
                Button::new("dry-run")
                    .label("Dry run")
                    .disabled(busy)
                    .on_click(move |_, window, cx| {
                        weak_dry
                            .update(cx, |this, cx| this.run(true, window, cx))
                            .ok();
                    }),
            )
            .child(
                // Default, not primary: the screen's one primary action isn't always Apply,
                // and it's disabled until there's a diff.
                Button::new("apply")
                    .label("Apply")
                    .kbd("secondary-s")
                    .disabled(apply_disabled)
                    .on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| this.run(false, window, cx)).ok();
                    }),
            )
    }

    // ----- Banner -----

    /// What other crates say about editing this object ([`ChromeRegistry::edit_notice`]).
    fn edit_notice(&self, cx: &Context<Self>) -> Option<SharedString> {
        let (target, live) = (self.object.as_ref()?, self.live.as_ref()?);
        ChromeRegistry::edit_notice(cx, target, live)
    }

    fn render_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = cx.colors().clone();
        let (icon, color, soft, message, actions): (
            IconName,
            Hsla,
            Hsla,
            SharedString,
            Vec<AnyElement>,
        ) = if self.pending.is_some() {
            (
                IconName::TriangleAlert,
                colors.yellow,
                colors.yellow_soft,
                "Object changed on the server.".into(),
                vec![
                    Button::new("merge")
                        .label("Merge")
                        .on_click(cx.listener(|this, _, window, cx| this.merge_pending(window, cx)))
                        .into_any_element(),
                    Button::new("reload")
                        .label("Reload")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.reload_pending(window, cx)),
                        )
                        .into_any_element(),
                    Button::new("keep")
                        .ghost()
                        .label("Keep mine")
                        .on_click(cx.listener(|this, _, _, cx| this.keep_mine(cx)))
                        .into_any_element(),
                ],
            )
        } else if self.state == LoadState::Gone {
            (
                IconName::TriangleAlert,
                colors.red,
                colors.red_soft,
                "Deleted on the server. Apply creates it again.".into(),
                Vec::new(),
            )
        } else if let Some(note) = self.draft_note.clone().filter(|_| self.is_new()) {
            // Where a draft's text came from (an operator's example…).
            (
                IconName::Info,
                colors.accent,
                colors.accent_soft,
                note,
                Vec::new(),
            )
        } else {
            // Another crate's note about the object (managed by Argo CD…).
            let notice = self.edit_notice(cx)?;
            (
                IconName::GitBranch,
                colors.accent,
                colors.accent_soft,
                notice,
                Vec::new(),
            )
        };
        Some(
            h_flex()
                .flex_none()
                .mx(u(10.0))
                .mb(u(10.0))
                .px(u(10.0))
                .py(u(8.0))
                .gap(u(8.0))
                .rounded(u(sizes::RADIUS_CARD))
                .bg(soft)
                .border_1()
                .border_color(color.opacity(0.38))
                .text_size(u(12.0))
                .text_color(colors.text_muted)
                .child(Icon::new(icon).size(14.0).color(color))
                .child(div().flex_1().min_w_0().child(message))
                .children(actions)
                .into_any_element(),
        )
    }

    // ----- Editor -----

    fn render_editor_area(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let placeholder: Option<String> = match &self.state {
            LoadState::Waiting => Some(format!("Connecting to {}…", self.cluster_name(cx))),
            LoadState::Loading if self.text(cx).is_empty() => Some("Loading…".into()),
            LoadState::Failed(err) => Some(err.clone()),
            _ => None,
        };
        let editor = Editor::new(&self.editor)
            .h_full()
            .bordered(false)
            .font_family(fonts::MONO)
            .text_size(u(12.5))
            .bg(colors.panel);
        let mut area = div()
            .relative()
            .flex_1()
            .min_h_0()
            .pt(u(8.0))
            .bg(colors.panel)
            .border_t_1()
            .border_color(colors.border_variant)
            .child(editor)
            .child(self.render_overlay(window, cx));
        if let Some(message) = placeholder {
            area = area.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(colors.panel)
                    .text_color(colors.text_faint)
                    .child(message),
            );
        }
        if self.picker_open {
            area = area.child(self.render_picker(cx));
        }
        area.into_any_element()
    }

    /// Paints over the editor: change markers in the gutter, code lenses and end-of-line
    /// diagnostics. Positions come from the editor's last layout (visible lines only).
    fn render_overlay(&self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let editor = self.editor.clone();
        let text = self.text(cx);
        let line_starts: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        let line_end = |offset: usize| parse::line_range(&text, offset).end;
        let markers: Vec<(usize, Marker)> = self
            .diff
            .markers
            .iter()
            .filter_map(|(line, m)| line_starts.get(*line).map(|o| (*o, *m)))
            .collect();
        // Tinted lines: errors red, added lines green (`.yl.e`, `.yl.a`).
        let mut tinted: Vec<(usize, Hsla)> = markers
            .iter()
            .filter(|(_, m)| *m == Marker::Added)
            .map(|(offset, _)| (*offset, colors.green_soft))
            .collect();
        for problem in self.all_problems() {
            if problem.severity == Severity::Error {
                let start = parse::line_range(&text, problem.range.start.min(text.len())).start;
                tinted.retain(|(o, _)| *o != start);
                tinted.push((start, colors.red_soft));
            }
        }
        // One message per line: the most severe.
        let mut messages: Vec<(usize, Severity, String)> = Vec::new();
        for problem in self.all_problems() {
            let end = line_end(problem.range.start.min(text.len()));
            if let Some(existing) = messages.iter_mut().find(|(e, _, _)| *e == end) {
                if problem.severity < existing.1 {
                    *existing = (end, problem.severity, problem.message.clone());
                }
                continue;
            }
            messages.push((end, problem.severity, problem.message.clone()));
        }
        let mut lenses: Vec<(usize, String, bool)> = Vec::new();
        if let Some(offset) = self.lenses.metadata
            && !self.is_new()
        {
            let managers = if self.managers.is_empty() {
                "none".to_string()
            } else {
                self.managers.join(", ")
            };
            let label = if self.options.hide_managed_fields {
                format!("managedFields hidden · {managers}")
            } else {
                format!("managedFields shown · {managers}")
            };
            lenses.push((line_end(offset), label, true));
        }
        if let Some(offset) = self.lenses.status {
            lenses.push((
                line_end(offset),
                "status · read-only · live from watch".into(),
                false,
            ));
        }
        let weak = self.weak();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let rem = window.rem_size();
                let state = editor.read(cx);
                let Some(line_height) = state.line_height() else {
                    return;
                };
                let mut quads = Vec::new();
                for (offset, color) in &tinted {
                    let Some(at) = state.range_to_bounds(&(*offset..*offset)) else {
                        continue;
                    };
                    quads.push(fill(
                        Bounds::new(
                            point(bounds.origin.x, at.origin.y),
                            size(bounds.size.width, line_height),
                        ),
                        *color,
                    ));
                }
                for (offset, marker) in &markers {
                    let Some(at) = state.range_to_bounds(&(*offset..*offset)) else {
                        continue;
                    };
                    let color = match marker {
                        Marker::Added => colors.green,
                        Marker::Modified => colors.accent,
                        Marker::Removed => colors.red,
                    };
                    let x = at.origin.x - u(8.0).to_pixels(rem);
                    let quad = match marker {
                        Marker::Removed => fill(
                            Bounds::new(
                                point(x, at.origin.y - px(1.)),
                                size(u(8.0).to_pixels(rem), px(2.)),
                            ),
                            color,
                        ),
                        _ => fill(
                            Bounds::new(point(x, at.origin.y), size(px(3.), line_height)),
                            color,
                        ),
                    };
                    quads.push(quad);
                }
                let mut texts: Vec<OverlayText> = Vec::new();
                let mut lens_hits: Vec<Bounds<Pixels>> = Vec::new();
                let small = u(12.0).to_pixels(rem);
                let font = gpui::font(fonts::UI);
                let shape = |window: &mut Window, text: &SharedString, color: Hsla| {
                    window.text_system().shape_line(
                        text.clone(),
                        small,
                        &[TextRun {
                            len: text.len(),
                            font: font.clone(),
                            color,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        }],
                        None,
                    )
                };
                for (offset, label, clickable) in &lenses {
                    let Some(at) = state.range_to_bounds(&(*offset..*offset)) else {
                        continue;
                    };
                    let origin = point(at.origin.x + u(24.0).to_pixels(rem), at.origin.y);
                    // Ellipsized at the editor's right edge (never cut mid-glyph).
                    let room =
                        bounds.origin.x + bounds.size.width - origin.x - u(12.0).to_pixels(rem);
                    let mut label: SharedString = label.clone().into();
                    if shape(window, &label, colors.text_dim).width > room {
                        let chars: Vec<char> = label.chars().collect();
                        let mut keep = chars.len();
                        while keep > 0 {
                            keep -= 1;
                            let cut: SharedString =
                                format!("{}…", chars[..keep].iter().collect::<String>()).into();
                            if shape(window, &cut, colors.text_dim).width <= room {
                                label = cut;
                                break;
                            }
                        }
                        if keep == 0 {
                            continue;
                        }
                    }
                    if *clickable {
                        let width = shape(window, &label, colors.text_dim).width;
                        lens_hits.push(Bounds::new(origin, size(width, line_height)));
                    }
                    texts.push((origin, label, colors.text_dim, None, false));
                }
                for (offset, severity, message) in &messages {
                    let Some(at) = state.range_to_bounds(&(*offset..*offset)) else {
                        continue;
                    };
                    let (bg, fg) = match severity {
                        Severity::Error => (colors.red_soft, colors.red),
                        Severity::Warning => (colors.yellow_soft, colors.yellow),
                        Severity::Info => (colors.grey_soft, colors.text_muted),
                    };
                    let message: String = message.chars().take(160).collect();
                    let origin = point(at.origin.x + u(18.0).to_pixels(rem), at.origin.y);
                    texts.push((origin, message.into(), fg, Some(bg), true));
                }
                window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                    for quad in quads {
                        window.paint_quad(quad);
                    }
                    let pad = u(8.0).to_pixels(rem);
                    for (origin, text, color, background, pill) in texts {
                        let shaped = shape(window, &text, color);
                        let y = origin.y + (line_height - small * 1.5) / 2.;
                        if let Some(bg) = background {
                            let pill_bounds = Bounds::new(
                                point(origin.x, y),
                                size(shaped.width + pad * 2., small * 1.5),
                            );
                            window.paint_quad(fill(pill_bounds, bg).corner_radii(px(5.)));
                        }
                        let x = if pill { origin.x + pad } else { origin.x };
                        shaped
                            .paint(
                                point(x, y + small * 0.25),
                                small,
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            )
                            .ok();
                    }
                });
                if !lens_hits.is_empty() {
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                            return;
                        }
                        if lens_hits.iter().any(|b| b.contains(&event.position)) {
                            cx.stop_propagation();
                            weak.update(cx, |this, cx| this.toggle_managed_fields(window, cx))
                                .ok();
                        }
                    });
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    // ----- New resource picker -----

    fn render_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let matches = self.picker_matches(cx);
        let has_text = !self.text(cx).trim().is_empty();
        let mut target = self.cluster_name(cx).to_string();
        if let Some(ns) = &self.namespace {
            target.push_str(&format!(" · {ns}"));
        }
        let mut templates = h_flex().flex_wrap().gap(u(6.0));
        for (ix, template) in TEMPLATES.iter().enumerate() {
            templates = templates.child(
                Button::new(("template", ix))
                    .small()
                    .icon(IconName::FilePlus)
                    .label(template.title)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.start_template(ix, window, cx)),
                    ),
            );
        }
        let mut list = v_flex().gap(u(1.0));
        for (ix, (gvr, gvk, namespaced)) in matches.into_iter().take(10).enumerate() {
            list = list.child(
                h_flex()
                    .id(("kind", ix))
                    .h(u(26.0))
                    .px(u(8.0))
                    .gap(u(8.0))
                    .rounded(u(6.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.hover))
                    .when(ix == 0, |this| this.bg(colors.selection))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.start_kind(&gvr, window, cx)),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(gvk.kind.clone()),
                    )
                    .child(
                        div()
                            .font_family(fonts::MONO)
                            .text_size(u(11.5))
                            .text_color(colors.text_dim)
                            .child(gvk.api_version()),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(u(11.5))
                            .text_color(colors.text_faint)
                            .child(if namespaced { "namespaced" } else { "cluster" }),
                    ),
            );
        }
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .pt(u(40.0))
            .bg(colors.background.opacity(0.85))
            .child(
                v_flex()
                    .w(u(520.0))
                    .max_h(u(460.0))
                    .p(u(16.0))
                    .gap(u(12.0))
                    .bg(colors.panel)
                    .border_1()
                    .border_color(colors.border)
                    .rounded(u(sizes::RADIUS_PANEL))
                    .shadow_lg()
                    .child(
                        h_flex()
                            .gap(u(8.0))
                            .child(Icon::new(IconName::FilePlus).color(colors.accent))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("New resource"),
                            )
                            .child(
                                div()
                                    .text_size(u(12.0))
                                    .text_color(colors.text_dim)
                                    .child(format!("in {target}")),
                            )
                            .child(div().flex_1())
                            .when(has_text, |this| {
                                this.child(IconButton::new("close-picker", IconName::X).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.picker_open = false;
                                        cx.notify();
                                    }),
                                ))
                            }),
                    )
                    .child(templates)
                    .child(
                        div()
                            .h(u(28.0))
                            .px(u(8.0))
                            .flex()
                            .items_center()
                            .rounded(u(sizes::RADIUS))
                            .bg(colors.input_background)
                            .border_1()
                            .border_color(colors.border)
                            .child(Input::new(&self.picker_query).appearance(false)),
                    )
                    .child(list)
                    .child(div().text_size(u(11.5)).text_color(colors.text_dim).child(
                        "Or paste YAML (several documents separated by ---) or drop files here.",
                    )),
            )
    }

    // ----- Bottom panel -----

    /// The bottom panel: the view bar's Segmented picks what it shows, so its header is only the
    /// title and the side-by-side and close buttons (no second tab row).
    fn render_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let side_by_side = Settings::get::<YamlSettings>(cx).side_by_side_diff;
        // No changes: a one-line bar instead of an empty pane.
        let collapsed = self.panel_tab == PanelTab::Diff && !self.is_new() && self.diff.is_empty();
        let title: SharedString = match self.panel_tab {
            PanelTab::Diff if collapsed => "Diff vs live · no changes".into(),
            PanelTab::Diff => "Diff vs live".into(),
            PanelTab::Problems => match self.all_problems().len() {
                0 => "Problems".into(),
                n => format!("Problems ({n})").into(),
            },
            PanelTab::History => "Revision history".into(),
            PanelTab::Results if self.results_dry_run => "Dry run results".into(),
            PanelTab::Results => "Apply results".into(),
        };
        let mut header = PanelHeader::new(title).bordered();
        if self.panel_tab == PanelTab::Diff && !collapsed {
            header = header.end_child(
                IconButton::new("side-by-side", IconName::Columns)
                    .toggled(side_by_side)
                    .tooltip("Side by side")
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(ToggleSideBySide), cx)
                    }),
            );
        }
        header = header.end_child(
            IconButton::new("close-panel", IconName::X)
                .tooltip("Close")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.panel_open = false;
                    cx.notify();
                })),
        );
        if collapsed {
            return v_flex()
                .flex_none()
                .border_t_1()
                .border_color(colors.border_variant)
                .child(header);
        }
        let (body, filled) = match self.panel_tab {
            PanelTab::Diff => self.render_diff(side_by_side, cx),
            PanelTab::Problems => self.render_problems(cx),
            PanelTab::History => self.render_history(cx),
            PanelTab::Results => (self.render_results(cx), true),
        };
        v_flex()
            .h(u(PANEL_HEIGHT))
            .flex_none()
            .border_t_1()
            .border_color(colors.border_variant)
            .child(header)
            .child(if filled {
                div()
                    .id("panel-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .py(u(6.0))
                    .child(body)
                    .into_any_element()
            } else {
                // A full-panel empty state, centred in the space under the header.
                v_flex().flex_1().min_h_0().child(body).into_any_element()
            })
    }

    fn empty(message: impl Into<SharedString>) -> AnyElement {
        EmptyState::new(message).into_any_element()
    }

    /// A bottom-panel body that is only an empty state (`false`: not a scrolling list).
    fn panel_empty(message: impl Into<SharedString>) -> (AnyElement, bool) {
        (Self::empty(message), false)
    }

    fn render_diff(&self, side_by_side: bool, cx: &mut Context<Self>) -> (AnyElement, bool) {
        let colors = cx.colors().clone();
        if self.is_new() {
            return Self::panel_empty(
                "A new resource: nothing to compare yet. Dry run validates it against the server.",
            );
        }
        if self.diff.is_empty() {
            return (
                EmptyState::new("No changes vs live")
                    .icon(IconName::Diff)
                    .into_any_element(),
                false,
            );
        }
        (diff_view(&self.diff, side_by_side, &colors), true)
    }

    fn render_problems(&self, cx: &mut Context<Self>) -> (AnyElement, bool) {
        let colors = cx.colors().clone();
        let problems = self.all_problems();
        if problems.is_empty() {
            let message = if Settings::get::<YamlSettings>(cx).validate {
                "No problems."
            } else {
                "No problems. Schema validation is off."
            };
            return Self::panel_empty(message);
        }
        let text = self.text(cx);
        let mut list = v_flex();
        for (ix, problem) in problems.into_iter().enumerate() {
            let (icon, color) = match problem.severity {
                Severity::Error => (IconName::CircleX, colors.red),
                Severity::Warning => (IconName::TriangleAlert, colors.yellow),
                Severity::Info => (IconName::Info, colors.text_dim),
            };
            let line = parse::line_of(&text, problem.range.start) + 1;
            let source = match problem.source {
                Source::Syntax => "yaml",
                Source::Schema => "schema",
                Source::Server => "server",
            };
            let offset = problem.range.start;
            list = list.child(
                h_flex()
                    .id(("problem", ix))
                    .px(u(14.0))
                    .py(u(3.0))
                    .gap(u(8.0))
                    .text_size(u(12.5))
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.hover))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.jump_to(offset, window, cx)),
                    )
                    .child(Icon::new(icon).size(13.0).color(color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(problem.message.clone()),
                    )
                    .when_some(problem.path.clone(), |this, path| {
                        this.child(
                            div()
                                .font_family(fonts::MONO)
                                .text_size(u(11.5))
                                .text_color(colors.text_dim)
                                .child(path),
                        )
                    })
                    .child(
                        div()
                            .text_size(u(11.5))
                            .text_color(colors.text_faint)
                            .child(format!("{source} · Ln {line}")),
                    ),
            );
        }
        (list.into_any_element(), true)
    }

    fn render_history(&self, cx: &mut Context<Self>) -> (AnyElement, bool) {
        let colors = cx.colors().clone();
        if self.is_new() {
            return Self::panel_empty("Revisions appear once the object exists.");
        }
        let now = jiff::Timestamp::now();
        let age = |ts: Option<&str>| {
            ts.and_then(kubyl_resources::format::timestamp)
                .map(|t| {
                    kubyl_resources::format::human_duration(kubyl_resources::format::seconds_since(
                        t, now,
                    ))
                })
                .unwrap_or_default()
        };
        let mut list = v_flex();
        if self.has_workload_history() {
            match &self.revisions {
                None => return Self::panel_empty("Loading revisions…"),
                Some(Err(err)) => return Self::panel_empty(err.clone()),
                Some(Ok(revisions)) if revisions.is_empty() => {
                    return Self::panel_empty("No revisions.");
                }
                Some(Ok(revisions)) => {
                    for (ix, revision) in revisions.iter().enumerate() {
                        let number = revision.revision;
                        list = list.child(
                            h_flex()
                                .id(("revision", ix))
                                .px(u(14.0))
                                .h(u(26.0))
                                .gap(u(10.0))
                                .text_size(u(12.5))
                                .hover(|s| s.bg(colors.hover))
                                .child(
                                    div()
                                        .w(u(44.0))
                                        .font_family(fonts::MONO)
                                        .child(format!("#{number}")),
                                )
                                .child(if revision.current {
                                    Pill::new("current", Tone::Good).into_any_element()
                                } else {
                                    div().w(u(58.0)).into_any_element()
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(fonts::MONO)
                                        .text_size(u(11.5))
                                        .text_color(colors.text_muted)
                                        .child(revision.images.join(", ")),
                                )
                                .when_some(revision.change_cause.clone(), |this, cause| {
                                    this.child(
                                        div()
                                            .max_w(u(220.0))
                                            .truncate()
                                            .text_color(colors.text_dim)
                                            .child(cause),
                                    )
                                })
                                .child(
                                    div()
                                        .w(u(40.0))
                                        .text_color(colors.text_dim)
                                        .child(age(revision.created.as_deref())),
                                )
                                .when(!revision.current, |this| {
                                    this.child(
                                        Button::new(("rollback", ix))
                                            .ghost()
                                            .label("Roll back")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.roll_back(number, window, cx)
                                            })),
                                    )
                                }),
                        );
                    }
                }
            }
            return (list.into_any_element(), true);
        }
        if self.local_history.is_empty() {
            return Self::panel_empty(
                "No applies from Kubyl yet. Kubyl keeps the last versions it applied (never Secrets).",
            );
        }
        let buffer = self.text(cx);
        for (ix, entry) in self.local_history.iter().enumerate() {
            let changes = diff::diff(&entry.yaml, &buffer, 0).change_count();
            list = list.child(
                h_flex()
                    .id(("local", ix))
                    .px(u(14.0))
                    .h(u(26.0))
                    .gap(u(10.0))
                    .text_size(u(12.5))
                    .hover(|s| s.bg(colors.hover))
                    .child(Icon::new(IconName::Clock).size(13.0))
                    .child(div().child(format!("Applied {} ago", age(Some(&entry.applied_at)))))
                    .child(
                        div()
                            .flex_1()
                            .text_color(colors.text_dim)
                            .child(if changes == 0 {
                                "same as the buffer".to_string()
                            } else {
                                format!("{changes} lines differ from the buffer")
                            }),
                    )
                    .child(
                        Button::new(("restore", ix))
                            .ghost()
                            .label("Load into editor")
                            .disabled(changes == 0)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.restore_history(ix, window, cx)
                            })),
                    ),
            );
        }
        (list.into_any_element(), true)
    }

    fn render_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let mut list = v_flex();
        for (ix, result) in self.results.iter().enumerate() {
            let (icon, color, message) = match &result.outcome {
                Outcome::Applied(_) => (
                    IconName::CircleCheck,
                    colors.green,
                    if self.results_dry_run {
                        "valid (dry run)".to_string()
                    } else {
                        "applied".to_string()
                    },
                ),
                Outcome::Conflicts(c) => {
                    let mut managers: Vec<&str> = c.iter().map(|c| c.manager.as_str()).collect();
                    managers.sort_unstable();
                    managers.dedup();
                    (
                        IconName::TriangleAlert,
                        colors.yellow,
                        format!("conflicts with {}", managers.join(", ")),
                    )
                }
                Outcome::Failed { message, .. } => (IconName::CircleX, colors.red, message.clone()),
            };
            let offset = result.span.start;
            list = list.child(
                h_flex()
                    .id(("result", ix))
                    .px(u(14.0))
                    .py(u(3.0))
                    .gap(u(8.0))
                    .text_size(u(12.5))
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.hover))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.jump_to(offset, window, cx)),
                    )
                    .child(Icon::new(icon).size(13.0).color(color))
                    .child(
                        div()
                            .w(u(34.0))
                            .text_color(colors.text_faint)
                            .child(format!("#{}", result.index + 1)),
                    )
                    .child(div().font_family(fonts::MONO).child(result.label.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(colors.text_muted)
                            .child(message),
                    ),
            );
        }
        list.into_any_element()
    }

    // ----- Sidebar -----

    fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let gvk = self.gvk.clone();
        let schema_doc = gvk.as_ref().and_then(|g| self.schema_lookup(g, cx));
        let source = match (&gvk, &schema_doc) {
            (Some(g), Some(_)) if crate::schema::is_builtin_group(&g.group) => "built-in",
            (Some(_), Some(_)) => "from CRD",
            (Some(_), None) if self.cluster.is_some() => "loading…",
            _ => "",
        };
        let mut outline = v_flex().py(u(6.0));
        match (&gvk, &schema_doc) {
            (Some(gvk), Some((doc, _))) => match Schema::for_gvk(doc, gvk) {
                Some(root) => {
                    let mut rows = Vec::new();
                    self.outline_rows(&root, &Path::default(), 0, &mut rows);
                    for (ix, row) in rows.into_iter().enumerate() {
                        outline = outline.child(self.render_outline_row(ix, row, &colors, cx));
                    }
                }
                None => {
                    outline = outline.child(Self::empty("No schema for this kind."));
                }
            },
            (None, _) => {
                outline = outline.child(Self::empty("Pick a kind to see its schema."));
            }
            _ => {}
        }

        let settings = Settings::get::<YamlSettings>(cx).clone();
        // Settings rows in a card, like the Clusters view's Loading section.
        let setting = |row: gpui::Div, first: bool| {
            row.px(u(11.0)).py(u(6.0)).when(!first, |this| {
                this.border_t_1().border_color(colors.border_variant)
            })
        };
        let mut editor_section = kubyl_ui::card(&colors).flex_none().child(setting(
            switch_row(
                "Schema validation",
                None,
                Toggle::new("toggle-validate", settings.validate).on_click(cx.listener(
                    |this, _, _, cx| {
                        Settings::update::<YamlSettings>(cx, |s| s.validate = !s.validate);
                        this.schedule_analysis(cx);
                    },
                )),
                &colors,
            ),
            true,
        ));
        if !self.is_new() {
            editor_section = editor_section.child(setting(
                switch_row(
                    "Hide managedFields",
                    None,
                    Toggle::new("toggle-managed", self.options.hide_managed_fields).on_click(
                        cx.listener(|this, _, window, cx| this.toggle_managed_fields(window, cx)),
                    ),
                    &colors,
                ),
                false,
            ));
        }
        if let Some(values) = &self.secret {
            let label = if values.route_key.is_some() {
                "Reveal the TLS key"
            } else {
                "Reveal secret values"
            };
            editor_section = editor_section.child(setting(
                switch_row(
                    label,
                    None,
                    Toggle::new("toggle-secrets", self.options.reveal_secrets).on_click(
                        cx.listener(|this, _, window, cx| this.toggle_secrets(window, cx)),
                    ),
                    &colors,
                ),
                false,
            ));
        }

        let card = || kubyl_ui::card(&colors).flex_none().text_size(u(12.0));
        let mut related = card();
        let related_count = self.related.len().min(MAX_RELATED_ROWS);
        let related_more = self.related.len() - related_count;
        for (ix, item) in self.related.iter().take(related_count).enumerate() {
            let icon = match item.relation {
                "Secret" | "Pull secret" | "TLS secret" => IconName::Key,
                "Issuer" => IconName::Shield,
                _ => IconName::Link,
            };
            let target = item.target.clone();
            related = related.child(
                h_flex()
                    .id(("related", ix))
                    .h(u(30.0))
                    .px(u(12.0))
                    .gap(u(8.0))
                    .when(ix + 1 < related_count || related_more > 0, |this| {
                        this.border_b_1().border_color(colors.border_variant)
                    })
                    .when(target.is_some(), |this| {
                        this.cursor_pointer().hover(|s| s.bg(colors.hover))
                    })
                    .on_click(move |_, window, cx| {
                        if let Some(target) = target.clone() {
                            window.dispatch_action(
                                Box::new(OpenView(ViewRequest::for_resource(
                                    ViewKind::Details,
                                    target,
                                ))),
                                cx,
                            );
                        }
                    })
                    .child(Icon::new(icon).size(13.0).color(colors.text_faint))
                    .child(
                        div()
                            .w(u(96.0))
                            .flex_none()
                            .truncate()
                            .text_color(colors.text_faint)
                            .child(item.relation),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(fonts::MONO)
                            .text_size(u(11.5))
                            .text_color(colors.accent)
                            .truncate()
                            .child(item.title.to_lowercase().replacen(' ', "/", 1)),
                    ),
            );
        }

        if related_more > 0 {
            related = related.child(
                div()
                    .px(u(12.0))
                    .py(u(6.0))
                    .text_color(colors.text_faint)
                    .child(format!("{related_more} more")),
            );
        }

        let checks = self.render_checks(schema_doc.is_some(), cx);
        let summary: Vec<String> = self.diff.summary.iter().take(8).cloned().collect();
        let more = self.diff.summary.len().saturating_sub(summary.len());
        let impact_count = summary.len();
        let mut impact = card();
        for (ix, line) in summary.into_iter().enumerate() {
            let (sign, rest) = line.split_at(line.find(' ').unwrap_or(0));
            let color = match sign {
                "+" => colors.green,
                "-" => colors.red,
                _ => colors.accent,
            };
            impact = impact.child(
                h_flex()
                    .h(u(28.0))
                    .px(u(12.0))
                    .gap(u(8.0))
                    .when(ix + 1 < impact_count || more > 0, |this| {
                        this.border_b_1().border_color(colors.border_variant)
                    })
                    .font_family(fonts::MONO)
                    .text_size(u(11.5))
                    .child(div().w(u(10.0)).text_color(color).child(sign.to_string()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(colors.text)
                            .child(rest.trim().to_string()),
                    ),
            );
        }
        if more > 0 {
            impact = impact.child(
                div()
                    .px(u(12.0))
                    .py(u(6.0))
                    .text_color(colors.text_faint)
                    .child(format!("{more} more in the diff")),
            );
        }

        v_flex()
            .w(u(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .bg(colors.panel)
            .border_l_1()
            .border_color(colors.border_variant)
            .child(
                v_flex()
                    .flex_none()
                    .px(u(10.0))
                    .pb(u(4.0))
                    .child(
                        h_flex()
                            .h(u(36.0))
                            .px(u(4.0))
                            .gap(u(6.0))
                            .text_size(u(11.5))
                            .text_color(colors.text_faint)
                            .child(
                                Icon::new(IconName::Shield)
                                    .size(12.0)
                                    .color(colors.text_faint),
                            )
                            .child("Pre-apply checks"),
                    )
                    .child(checks)
                    .when(impact_count > 0, |this| {
                        this.child(
                            div()
                                .pt(u(12.0))
                                .child(Section::new("impact", "Impact").child(impact)),
                        )
                    })
                    .when(related_count > 0, |this| {
                        this.child(
                            div()
                                .pt(u(12.0))
                                .child(Section::new("related", "Related objects").child(related)),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .px(u(14.0))
                    .pt(u(12.0))
                    .pb(u(4.0))
                    .gap(u(6.0))
                    .text_size(u(11.0))
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text_faint)
                            .child("Schema"),
                    )
                    .child(div().text_color(colors.text_faint).child(source)),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("outline")
                            .size_full()
                            .overflow_y_scroll()
                            .child(outline),
                    )
                    // Rows fade out above the Editor section instead of being cut mid-row.
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .h(u(16.0))
                            .bg(gpui::linear_gradient(
                                0.,
                                gpui::linear_color_stop(colors.panel, 0.),
                                gpui::linear_color_stop(colors.panel.opacity(0.), 1.),
                            )),
                    ),
            )
            .child(
                v_flex()
                    .flex_none()
                    .px(u(14.0))
                    .pb(u(12.0))
                    .border_t_1()
                    .border_color(colors.border_variant)
                    .pt(u(12.0))
                    .child(Section::new("editor", "Editor").child(editor_section)),
            )
    }

    /// The pre-apply check list (`.chk`): syntax, schema, server dry run, edit notices.
    fn render_checks(&self, has_schema: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let text = self.text(cx);
        let validate = Settings::get::<YamlSettings>(cx).validate;
        #[derive(Clone, Copy)]
        enum Tone {
            Ok,
            Err,
            Warn,
            Idle,
        }
        let problems = self.all_problems();
        let first_line = |source: Source| {
            problems
                .iter()
                .filter(|p| p.source == source && p.severity == Severity::Error)
                .map(|p| parse::line_of(&text, p.range.start) + 1)
                .min()
        };
        let count = |source: Source, severity: Severity| {
            problems
                .iter()
                .filter(|p| p.source == source && p.severity == severity)
                .count()
        };
        let errors = |n: usize, line: Option<usize>| {
            let mut s = format!("{n} error{}", if n == 1 { "" } else { "s" });
            if let Some(line) = line {
                s.push_str(&format!(" · line {line}"));
            }
            s
        };
        let mut rows: Vec<(Tone, SharedString, String, Option<PanelTab>)> = Vec::new();

        let syntax = count(Source::Syntax, Severity::Error);
        rows.push(if syntax == 0 {
            (Tone::Ok, "YAML syntax".into(), "valid".into(), None)
        } else {
            (
                Tone::Err,
                "YAML syntax".into(),
                errors(syntax, first_line(Source::Syntax)),
                Some(PanelTab::Problems),
            )
        });

        let schema_errors = count(Source::Schema, Severity::Error);
        let schema_warnings = count(Source::Schema, Severity::Warning);
        rows.push(if !validate {
            (
                Tone::Idle,
                "OpenAPI schema".into(),
                "validation off".into(),
                None,
            )
        } else if self.gvk.is_none() {
            (
                Tone::Idle,
                "OpenAPI schema".into(),
                "no kind yet".into(),
                None,
            )
        } else if !has_schema {
            let note = if self.cluster.is_some() {
                "loading the schema…"
            } else {
                "no schema"
            };
            (Tone::Idle, "OpenAPI schema".into(), note.into(), None)
        } else if schema_errors > 0 {
            (
                Tone::Err,
                "OpenAPI schema".into(),
                errors(schema_errors, first_line(Source::Schema)),
                Some(PanelTab::Problems),
            )
        } else if schema_warnings > 0 {
            (
                Tone::Warn,
                "OpenAPI schema".into(),
                format!(
                    "{schema_warnings} warning{}",
                    if schema_warnings == 1 { "" } else { "s" }
                ),
                Some(PanelTab::Problems),
            )
        } else {
            (Tone::Ok, "OpenAPI schema".into(), "valid".into(), None)
        });

        let title: SharedString = if !self.results.is_empty() && !self.results_dry_run {
            "Last apply".into()
        } else {
            "Server dry run".into()
        };
        let failed = self
            .results
            .iter()
            .filter(|r| matches!(r.outcome, Outcome::Failed { .. }))
            .count();
        let conflicts = self
            .results
            .iter()
            .filter(|r| matches!(r.outcome, Outcome::Conflicts(_)))
            .count();
        rows.push(if self.busy.is_some() {
            (Tone::Idle, title, "running…".into(), None)
        } else if self.results.is_empty() {
            let note = if syntax + schema_errors > 0 {
                "waiting for a valid schema"
            } else {
                "not run yet"
            };
            (Tone::Idle, title, note.into(), None)
        } else if failed > 0 {
            (
                Tone::Err,
                title,
                format!("{failed} rejected by the server"),
                Some(PanelTab::Results),
            )
        } else if conflicts > 0 {
            (
                Tone::Warn,
                title,
                format!("{conflicts} with field conflicts"),
                Some(PanelTab::Results),
            )
        } else {
            let note = if self.results_dry_run {
                "accepted by the server"
            } else {
                "applied"
            };
            (Tone::Ok, title, note.into(), Some(PanelTab::Results))
        });

        if let Some(notice) = self.edit_notice(cx) {
            let (head, rest) = match notice.split_once(": ") {
                Some((head, rest)) => (head.to_string(), rest.to_string()),
                None => ("Managed elsewhere".to_string(), notice.to_string()),
            };
            rows.push((Tone::Warn, head.into(), rest, None));
        }

        let total = rows.len();
        let weak = self.weak();
        v_flex().children(rows.into_iter().enumerate().map(
            move |(ix, (tone, title, note, tab))| {
                let (bg, fg, glyph) = match tone {
                    Tone::Ok => (colors.green_soft, colors.green, IconName::Check),
                    Tone::Err => (colors.red_soft, colors.red, IconName::X),
                    Tone::Warn => (colors.yellow_soft, colors.yellow, IconName::TriangleAlert),
                    Tone::Idle => (colors.grey_soft, colors.grey, IconName::Minus),
                };
                let weak = weak.clone();
                h_flex()
                    .id(("check", ix))
                    .px(u(6.0))
                    .py(u(9.0))
                    .gap(u(10.0))
                    .when(ix + 1 < total, |this| {
                        this.border_b_1().border_color(colors.border_variant)
                    })
                    .when(tab.is_some(), |this| {
                        this.cursor_pointer().hover(|s| s.bg(colors.hover))
                    })
                    .on_click(move |_, _, cx| {
                        if let Some(tab) = tab {
                            weak.update(cx, |this, cx| this.show_tab(tab, cx)).ok();
                        }
                    })
                    .child(
                        h_flex()
                            .flex_none()
                            .size(u(22.0))
                            .justify_center()
                            .rounded_full()
                            .bg(bg)
                            .child(Icon::new(glyph).size(11.0).color(fg)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(u(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(u(11.5))
                                    .text_color(colors.text_faint)
                                    .child(note),
                            ),
                    )
            },
        ))
    }

    fn outline_rows<'a>(
        &self,
        schema: &Schema<'a>,
        path: &Path,
        depth: usize,
        rows: &mut Vec<OutlineRow>,
    ) {
        let required = schema.required();
        for (name, child) in schema.properties() {
            if rows.len() >= MAX_OUTLINE_ROWS {
                return;
            }
            if depth == 0 && matches!(name, "apiVersion" | "kind" | "status") {
                continue;
            }
            let child_path = path.push_key(name);
            let key = child_path.to_string();
            // Arrays of objects expand into their item's fields.
            let (expandable_schema, suffix) = match child.type_name() {
                Some("array") => (child.items().filter(|i| !i.properties().is_empty()), true),
                _ => (
                    Some(child.clone()).filter(|c| !c.properties().is_empty()),
                    false,
                ),
            };
            let expanded = self.expanded.contains(&key);
            rows.push(OutlineRow {
                path: child_path.clone(),
                name: name.to_string(),
                type_label: child.type_label(),
                depth,
                required: required.contains(&name),
                expandable: expandable_schema.is_some(),
                expanded,
            });
            if expanded && let Some(inner) = expandable_schema {
                let inner_path = if suffix {
                    child_path.push_index(0)
                } else {
                    child_path
                };
                self.outline_rows(&inner, &inner_path, depth + 1, rows);
            }
        }
    }

    fn render_outline_row(
        &self,
        ix: usize,
        row: OutlineRow,
        colors: &Colors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let key = row.path.to_string();
        let display = {
            let mut p = row.path.clone();
            while matches!(p.0.last(), Some(parse::Seg::Index(_))) {
                p.0.pop();
            }
            p.to_string().replace("[0]", "")
        };
        let on = self
            .cursor_path
            .as_deref()
            .map(|p| p.replace(|c: char| c == '[' || c.is_ascii_digit() || c == ']', ""))
            == Some(display);
        let path = row.path.clone();
        let expandable = row.expandable;
        h_flex()
            .id(("field", ix))
            .h(u(sizes::TREE_ROW))
            .pl(u(12.0 + row.depth as f32 * 14.0))
            .pr(u(12.0))
            .gap(u(4.0))
            .cursor_pointer()
            .when(on, |this| this.bg(colors.selection))
            .hover(|s| s.bg(colors.hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                if expandable && !this.expanded.remove(&key) {
                    this.expanded.insert(key.clone());
                }
                let target = Path(
                    path.0
                        .iter()
                        .filter(|s| matches!(s, parse::Seg::Key(_)))
                        .cloned()
                        .collect(),
                );
                if path.0.iter().all(|s| matches!(s, parse::Seg::Key(_))) {
                    this.go_to_field(&target, window, cx);
                }
                cx.notify();
            }))
            .child(div().w(u(12.0)).when(row.expandable, |this| {
                this.child(
                    Icon::new(if row.expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(11.0)
                    .color(colors.text_faint),
                )
            }))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .font_family(fonts::MONO)
                    .text_size(u(12.0))
                    .text_color(if on { colors.text } else { colors.text_muted })
                    .child(div().truncate().child(row.name))
                    .when(row.required, |this| {
                        this.child(div().text_color(colors.red).child(" *"))
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(fonts::MONO)
                    .text_size(u(11.0))
                    .text_color(colors.cyan)
                    .child(row.type_label),
            )
    }
}

/// Text the overlay paints: origin, text, color, pill background, and whether it's a pill.
type OverlayText = (gpui::Point<Pixels>, SharedString, Hsla, Option<Hsla>, bool);

struct OutlineRow {
    path: Path,
    name: String,
    type_label: String,
    depth: usize,
    required: bool,
    expandable: bool,
    expanded: bool,
}

/// A diff's hunks as the editor's Diff panel shows them (unified or side by side), for other
/// views that compare two renderings of an object (Argo CD's desired vs live).
pub fn diff_view(line_diff: &LineDiff, side_by_side: bool, colors: &Colors) -> AnyElement {
    let removed_bg = colors.red_soft;
    let removed_fg = colors.red;
    let added_bg = colors.green_soft;
    let added_fg = colors.green;
    let mut out = v_flex()
        .font_family(fonts::MONO)
        .text_size(u(12.5))
        .line_height(u(21.0));
    for hunk in &line_diff.hunks {
        out = out.child(
            div()
                .px(u(14.0))
                .text_color(colors.text_dim)
                .child(format!("@@ {} @@", hunk.section)),
        );
        if side_by_side {
            for row in diff::side_by_side(hunk) {
                let cell = |side: Option<(usize, String)>, bg: Hsla, fg: Hsla| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(u(14.0))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .when(row.changed && side.is_some(), |this| {
                            this.bg(bg).text_color(fg)
                        })
                        .when(!row.changed, |this| this.text_color(colors.text_muted))
                        .child(side.map(|(_, t)| t).unwrap_or_default())
                };
                out = out.child(
                    h_flex()
                        .child(cell(row.left.clone(), removed_bg, removed_fg))
                        .child(div().w(px(1.)).h_full().bg(colors.border_variant))
                        .child(cell(row.right.clone(), added_bg, added_fg)),
                );
            }
        } else {
            for line in &hunk.lines {
                let (sign, bg, fg) = match line.tag {
                    Tag::Removed => ("-", Some(removed_bg), removed_fg),
                    Tag::Added => ("+", Some(added_bg), added_fg),
                    Tag::Equal => (" ", None, colors.text_muted),
                };
                out = out.child(
                    div()
                        .px(u(14.0))
                        .whitespace_nowrap()
                        .text_color(fg)
                        .when_some(bg, |this, bg| this.bg(bg))
                        .child(format!("{sign} {}", line.text)),
                );
            }
        }
    }
    out.into_any_element()
}
