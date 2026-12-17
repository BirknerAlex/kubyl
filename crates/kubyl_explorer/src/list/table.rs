//! Rendering of [`ResourceListView`]: toolbar, header, virtualized rows and the key-hint bar.

use std::ops::Range;

use gpui::{
    AnyElement, Context, ElementId, Focusable as _, FontWeight, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, SharedString, Window, div, prelude::*, uniform_list,
};
use gpui_component::input::Input;
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use kubyl_core::Tone;
use kubyl_core::{ActionRegistry, Align, CellButton, CellValue, ColumnDef, ColumnWidth};
use kubyl_ui::{
    ActiveColors, Colors, EmptyState, FilterChip, Icon, IconName, KeyHints, LiveIndicator,
    ProgressBar, StatusPill, dropdown_button, filter_field, fonts, h_flex, sizes, tone_color,
    truncate_middle, u, v_flex,
};

use super::{
    CopySelection, ExtendNext, ExtendPrevious, FILTER_CONTEXT, FocusFilter, FocusTable,
    OpenSelected, PAGE, PodBucket, Resize, ResourceListView, SelectAll, SelectFirst, SelectLast,
    SelectNext, SelectPageDown, SelectPageUp, SelectPrevious, SetFilter, ShownCells, ToggleMark,
    ToggleWide, shown_cell,
};

const ROW_HEIGHT: f32 = 32.0;
const MIN_COLUMN_WIDTH: f32 = 40.0;

pub(super) fn render(
    view: &mut ResourceListView,
    window: &mut Window,
    cx: &mut Context<ResourceListView>,
) -> impl IntoElement {
    let colors = cx.colors().clone();
    view.no_metrics = view.metrics_unavailable(cx);
    let columns = shown_columns(view, window);
    let hints = view.hints(cx);
    let toolbar = render_toolbar(view, window, cx);
    let header = render_header(view, &columns, cx);
    let empty = view.empty_message(cx);
    let resizing = view.resize.is_some();
    let focus = view.focus.clone();

    let body = match empty {
        Some(message) => {
            // No rows are drawn, so a stale snapshot would report a change on every tick.
            view.shown = None;
            EmptyState::new(message).into_any_element()
        }
        None => uniform_list(
            "rows",
            view.rows.len(),
            cx.processor(move |this, range: Range<usize>, window, cx| {
                render_rows(this, range, window, cx)
            }),
        )
        .flex_1()
        .track_scroll(&view.scroll)
        .into_any_element(),
    };

    let context_focus = focus.clone();
    let weak = cx.entity().downgrade();
    let table = v_flex()
        .id("resource-table")
        .key_context(view.key_context(cx))
        .track_focus(&focus)
        .flex_1()
        .min_h_0()
        .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.move_selection(1, false, cx)))
        .on_action(
            cx.listener(|this, _: &SelectPrevious, _, cx| this.move_selection(-1, false, cx)),
        )
        .on_action(cx.listener(|this, _: &ExtendNext, _, cx| this.move_selection(1, true, cx)))
        .on_action(cx.listener(|this, _: &ExtendPrevious, _, cx| this.move_selection(-1, true, cx)))
        .on_action(cx.listener(|this, _: &SelectFirst, _, cx| {
            this.marked.clear();
            this.select_index(Some(0), cx)
        }))
        .on_action(cx.listener(|this, _: &SelectLast, _, cx| {
            this.marked.clear();
            this.select_index(Some(usize::MAX), cx)
        }))
        .on_action(cx.listener(|this, _: &SelectPageDown, _, cx| {
            this.move_selection(PAGE as isize, false, cx)
        }))
        .on_action(cx.listener(|this, _: &SelectPageUp, _, cx| {
            this.move_selection(-(PAGE as isize), false, cx)
        }))
        .on_action(cx.listener(|this, _: &ToggleMark, _, cx| {
            if let Some(id) = this.selected.clone()
                && !this.marked.remove(&id)
            {
                this.marked.insert(id);
            }
            this.publish_selection(cx);
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &SelectAll, window, cx| {
            // After a click in a details pane, `⌘A` means that pane's text.
            if kubyl_ui::select_all_in_pressed_scope(window, cx) {
                return;
            }
            this.marked = this.rows.iter().map(|r| r.id()).collect();
            this.publish_selection(cx);
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &OpenSelected, window, cx| this.open_selected(window, cx)))
        .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
            let focus = this.filter_input.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        }))
        .on_action(cx.listener(|this, _: &ToggleWide, window, cx| this.toggle_wide(window, cx)))
        .on_action(
            cx.listener(|this, _: &kubyl_core::actions::ExportCsv, _, cx| this.export_csv(cx)),
        )
        .on_action(
            |_: &CopySelection, window, cx| match kubyl_ui::selected_text(window, cx) {
                Some(text) => cx.write_to_clipboard(gpui::ClipboardItem::new_string(text)),
                None => window.dispatch_action(Box::new(crate::actions::CopyName), cx),
            },
        )
        .on_action(cx.listener(|this, action: &SetFilter, window, cx| {
            this.apply_filter(&action.query, window, cx)
        }))
        .child(header)
        .child(body)
        .when(resizing, |this| {
            this.cursor_col_resize()
                .on_mouse_move(cx.listener(drag_resize))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.resize = None;
                        cx.notify();
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.resize = None;
                        cx.notify();
                    }),
                )
        })
        .context_menu(move |menu, _, cx| {
            let mut menu = menu.action_context(context_focus.clone());
            let selection = kubyl_resources::ResourceSelection::global(cx).clone();
            if let Some(primary) = selection.primary() {
                let caps = selection.caps.clone();
                for spec in ActionRegistry::global(cx).all() {
                    let applies = spec
                        .context
                        .as_deref()
                        .is_some_and(|c| c.starts_with(super::CONTEXT))
                        && spec.is_available(&primary.target, &caps)
                        && spec.hint.is_some();
                    if applies {
                        let label = spec.hint.clone().unwrap_or_else(|| spec.name.clone());
                        menu = menu.menu(label, spec.action());
                    }
                }
                menu = menu.separator();
                menu = menu.menu("Copy Name", Box::new(crate::actions::CopyName));
                menu = menu.menu("Copy YAML", Box::new(crate::actions::CopyYaml));
                menu = menu.menu("Open in New Tab", Box::new(crate::actions::OpenInNewTab));
                menu = menu.menu("Open in Split", Box::new(crate::actions::OpenInSplit));
            }
            let weak = weak.clone();
            menu.separator()
                .item(
                    PopupMenuItem::new("Add Namespace to Favorites").on_click(move |_, _, cx| {
                        weak.update(cx, |view, cx| view.favorite_namespace(cx)).ok();
                    }),
                )
        });

    v_flex()
        .size_full()
        .bg(colors.background)
        .child(toolbar)
        .child(table)
        .child(KeyHints::new(hints))
}

fn render_toolbar(
    view: &mut ResourceListView,
    window: &mut Window,
    cx: &mut Context<ResourceListView>,
) -> impl IntoElement + use<> {
    let colors = cx.colors().clone();
    let total = view.rows.len();
    let (live_label, live_tone) = view.status_summary(cx);
    let filter_focused = view
        .filter_input
        .read(cx)
        .focus_handle(cx)
        .is_focused(window);
    let weak = cx.entity().downgrade();

    let crumb = h_flex()
        .flex_none()
        .gap(u(6.0))
        .text_color(colors.text_dim)
        .child(Icon::new(view.icon()).color(colors.accent))
        .child(
            div()
                .text_color(colors.text)
                .font_weight(FontWeight::MEDIUM)
                .child(view.kind_label()),
        )
        .child("·")
        .child(format!("{total} {}", view.namespace_label()))
        // Pods count their failing ones on the Failing chip.
        .when(view.failing > 0 && !view.shows_pods(), |this| {
            this.child(
                div()
                    .text_color(colors.red)
                    .child(format!("· {} failing", view.failing)),
            )
        });

    // Pods: All · Failing · Pending · Running · Completed, each filtering the rows.
    let status_chips = view.shows_pods().then(|| {
        let counts = view.pod_counts;
        let chip = |id: &'static str,
                    label: &'static str,
                    count: usize,
                    alert: Option<gpui::Hsla>,
                    filter: Option<PodBucket>,
                    cx: &mut Context<ResourceListView>| {
            let alert = alert.filter(|_| count > 0);
            FilterChip::new(id, label)
                .count(count)
                .when_some(alert, |this, color| this.dot(color))
                .alert(alert)
                .selected(view.pod_filter == filter)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.set_pod_filter(filter, window, cx)),
                )
        };
        let mut chips = h_flex()
            .flex_none()
            .gap(u(4.0))
            .child(chip("pods-all", "All", counts.all, None, None, cx));
        for bucket in PodBucket::ALL {
            let (id, alert) = match bucket {
                PodBucket::Failing => ("pods-failing", Some(colors.red)),
                PodBucket::Pending => ("pods-pending", Some(colors.yellow)),
                PodBucket::Running => ("pods-running", None),
                PodBucket::Completed => ("pods-completed", None),
            };
            chips = chips.child(chip(
                id,
                bucket.label(),
                counts.get(bucket),
                alert,
                Some(bucket),
                cx,
            ));
        }
        chips
    });

    // UI font for the placeholder and the query, like every filter field.
    let filter = filter_field(filter_focused, &colors)
        .key_context(FILTER_CONTEXT)
        .on_action(cx.listener(|this, _: &FocusTable, window, cx| this.focus.focus(window, cx)))
        .w(u(300.0))
        .min_w(u(90.0))
        .flex_shrink(1.0)
        .when(view.filter_error.is_some(), |this| {
            this.border_color(colors.red)
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(&view.filter_input).appearance(false)),
        );

    let column_ids: Vec<(SharedString, SharedString, bool)> = view
        .columns
        .iter()
        .filter(|c| c.id.as_ref() != "name" && (view.prefs.wide || !c.wide))
        .filter(|c| !(view.no_metrics && matches!(c.id.as_ref(), "cpu" | "memory")))
        .map(|c| {
            let visible = !view.prefs.hidden.iter().any(|h| h == c.id.as_ref());
            (c.id.clone(), c.title.clone(), visible)
        })
        .collect();
    let wide = view.prefs.wide;
    let columns_weak = weak.clone();
    let columns_button = dropdown_button(
        "columns",
        "Columns",
        Some(IconName::SlidersVertical),
        &colors,
    )
    .flex_none()
    .dropdown_menu(move |menu, _, _| {
        let mut menu = menu.label("Columns");
        for (id, title, visible) in &column_ids {
            let weak = columns_weak.clone();
            let id = id.clone();
            menu = menu.item(
                PopupMenuItem::new(title.clone())
                    .checked(*visible)
                    .on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| this.toggle_column(&id, window, cx))
                            .ok();
                    }),
            );
        }
        let weak = columns_weak.clone();
        let export = columns_weak.clone();
        menu.separator()
            .item(PopupMenuItem::new("Wide (-o wide)").checked(wide).on_click(
                move |_, window, cx| {
                    weak.update(cx, |this, cx| this.toggle_wide(window, cx))
                        .ok();
                },
            ))
            .separator()
            .item(PopupMenuItem::new("Export CSV…").on_click(move |_, _, cx| {
                export.update(cx, |this, cx| this.export_csv(cx)).ok();
            }))
    });

    h_flex()
        .flex_none()
        .h(u(44.0))
        .px(u(16.0))
        .gap(u(8.0))
        .border_b_1()
        .border_color(colors.border_variant)
        .overflow_hidden()
        // Pods: the chips carry the counts (the toolbar above names the kind).
        .when(status_chips.is_none(), |this| this.child(crumb))
        .children(status_chips)
        .child(div().flex_1())
        .child(filter)
        .child(columns_button)
        .child(
            div().flex_none().child(match live_tone {
                // Problems keep their color; otherwise the stream's state (`.live`).
                Tone::Bad | Tone::Warning => {
                    StatusPill::new(capitalize(&live_label), live_tone).into_any_element()
                }
                tone => LiveIndicator::new(tone == Tone::Good)
                    .label(capitalize(&live_label))
                    .into_any_element(),
            }),
        )
}

/// `live` → `Live`.
fn capitalize(text: &str) -> SharedString {
    let mut chars = text.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect::<String>())
        .unwrap_or_default()
        .into()
}

/// A column's cell. A narrow table ends in an ellipsis instead of glyphs cut by the row's
/// edge: the last column gives way first (to nothing), then the other fixed ones.
fn column_cell(def: &ColumnDef, last: bool) -> gpui::Div {
    let cell = div().min_w_0().overflow_hidden().pr(u(8.0));
    let cell = match def.width {
        ColumnWidth::Fixed(width) if last => cell.flex_shrink(1000.0).w(u(width)),
        ColumnWidth::Fixed(width) => cell.flex_shrink(1.0).w(u(width)),
        ColumnWidth::Flex { weight, min } => {
            cell.flex_basis(u(0.0)).flex_grow(weight).min_w(u(min))
        }
    };
    match def.align {
        Align::Start => cell,
        Align::End => cell.flex().justify_end().pr(u(18.0)),
    }
}

fn render_header(
    view: &ResourceListView,
    columns: &[ColumnDef],
    cx: &mut Context<ResourceListView>,
) -> impl IntoElement + use<> {
    let colors = cx.colors().clone();
    let last = columns.len().saturating_sub(1);
    h_flex()
        .flex_none()
        .h(u(sizes::TABLE_HEADER))
        .px(u(16.0))
        .bg(colors.subheader_background)
        .border_b_1()
        .border_color(colors.border_variant)
        .text_size(u(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.text_faint)
        .whitespace_nowrap()
        .overflow_hidden()
        .children(columns.iter().enumerate().map(|(ix, def)| {
            let id = def.id.clone();
            // Problems first isn't Name order: no column claims it then.
            let sorted = match &view.sort {
                Some((column, ascending)) if *column == def.id => Some(*ascending),
                None if def.id.as_ref() == "name" && !view.problems_first() => Some(true),
                _ => None,
            };
            let resizable = matches!(def.width, ColumnWidth::Fixed(_));
            let resize_id = id.clone();
            column_cell(def, ix == last)
                .relative()
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("sort-{id}").into()))
                        .min_w_0()
                        .gap(u(3.0))
                        .cursor_pointer()
                        .when(sorted.is_some(), |this| this.text_color(colors.text_muted))
                        .child(div().min_w_0().truncate().child(def.title.clone()))
                        .when_some(sorted, |this, ascending| {
                            this.child(
                                Icon::new(if ascending {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ArrowUp
                                })
                                .size(10.0)
                                .color(colors.text_dim),
                            )
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_sort(id.clone(), window, cx)
                        })),
                )
                .when(resizable, |this| {
                    this.child(
                        div()
                            .id(ElementId::Name(format!("resize-{resize_id}").into()))
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right(u(-3.0))
                            .w(u(6.0))
                            .cursor_col_resize()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                    let width = this
                                        .visible_columns()
                                        .iter()
                                        .find(|c| c.id == resize_id)
                                        .and_then(|c| match c.width {
                                            ColumnWidth::Fixed(w) => Some(w),
                                            ColumnWidth::Flex { .. } => None,
                                        });
                                    if let Some(width) = width {
                                        this.resize = Some(Resize {
                                            column: resize_id.clone(),
                                            start_x: event.position.x,
                                            start_width: width,
                                        });
                                        cx.stop_propagation();
                                    }
                                }),
                            ),
                    )
                })
        }))
}

fn drag_resize(
    this: &mut ResourceListView,
    event: &MouseMoveEvent,
    window: &mut Window,
    cx: &mut Context<ResourceListView>,
) {
    let Some(resize) = &this.resize else {
        return;
    };
    let scale = f32::from(window.rem_size()) / 16.0;
    let delta = f32::from(event.position.x - resize.start_x) / scale;
    let width = (resize.start_width + delta).max(MIN_COLUMN_WIDTH);
    this.widths.insert(resize.column.clone(), width);
    cx.notify();
}

fn render_rows(
    view: &mut ResourceListView,
    range: Range<usize>,
    window: &mut Window,
    cx: &mut Context<ResourceListView>,
) -> Vec<AnyElement> {
    let colors = cx.colors().clone();
    let columns = shown_columns(view, window);
    let last = columns.len().saturating_sub(1);
    let name_chars = name_chars(view, &columns, window);
    let mut shown = Vec::with_capacity(range.len() * columns.len());
    let elements = range
        .clone()
        .filter_map(|index| {
            let row = view.rows.get(index)?.clone();
            let selected = view.selected_index == Some(index);
            let marked = view.is_marked(&row);
            let hover = colors.hover;
            Some(
                h_flex()
                    .id(ElementId::Integer(index as u64))
                    .relative()
                    .w_full()
                    .h(u(ROW_HEIGHT))
                    .px(u(16.0))
                    .border_b_1()
                    .border_color(colors.row_border)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_size(u(sizes::UI_FONT))
                    .text_color(colors.text)
                    .when(marked, |this| this.bg(colors.accent_soft.opacity(0.6)))
                    .map(|this| {
                        if selected {
                            this.bg(colors.accent_soft)
                        } else {
                            this.hover(move |s| s.bg(hover))
                        }
                    })
                    // Selected and marked rows (`tr.sel`): a 2 px accent bar at the left edge.
                    .when(marked || selected, |this| {
                        this.child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(u(2.0))
                                .bg(colors.accent),
                        )
                    })
                    .children(columns.iter().enumerate().map(|(ix, def)| {
                        let value = view.cell(&row, def, cx);
                        shown.push(shown_cell(&value));
                        let value = match value {
                            // Generated names differ at the end: keep it visible.
                            CellValue::Text(name) if def.id.as_ref() == "name" => {
                                match name_chars {
                                    Some(max) => CellValue::Text(truncate_middle(&name, max)),
                                    None => CellValue::Text(name),
                                }
                            }
                            value => value,
                        };
                        let element = match value {
                            CellValue::Buttons(buttons) => {
                                let target = view.row_ref(&row);
                                render_buttons(index, def, buttons, target, &colors)
                            }
                            value => render_cell(value, def, &colors),
                        };
                        column_cell(def, ix == last).child(element)
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, window, cx| {
                            let already = this.selected_index == Some(index)
                                || this.rows.get(index).is_some_and(|r| this.is_marked(r));
                            if !already {
                                this.click_row(index, gpui::Modifiers::default(), window, cx);
                            }
                        }),
                    )
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            this.click_row(index, event.modifiers(), window, cx);
                            if event.click_count() == 2 {
                                this.open_selected(window, cx);
                            }
                        }),
                    )
                    .into_any_element(),
            )
        })
        .collect();
    // `uniform_list` measures a row first and renders the visible ones last, so this ends up
    // describing what is on screen.
    view.shown = Some(ShownCells {
        range,
        columns,
        cells: shown,
    });
    elements
}

/// The visible columns that fit the list's width at the last layout: when the fixed widths and
/// the flex minimums don't fit, whole columns go from the right (Age, Node, Restarts…) before
/// any header or cell would be cut. Name and Status always stay.
fn shown_columns(view: &ResourceListView, window: &Window) -> Vec<ColumnDef> {
    let columns = view.visible_columns();
    let scale = f32::from(window.rem_size()) / 16.0;
    let width = f32::from(view.scroll.0.borrow().base_handle.bounds().size.width) / scale;
    fit_columns(columns, width)
}

/// See [`shown_columns`]. `width <= 0` (before the first layout) keeps every column.
fn fit_columns(mut columns: Vec<ColumnDef>, width: f32) -> Vec<ColumnDef> {
    if width <= 0.0 {
        return columns;
    }
    let needed = |columns: &[ColumnDef]| {
        32.0 + columns
            .iter()
            .map(|c| match c.width {
                ColumnWidth::Fixed(w) => w,
                ColumnWidth::Flex { min, .. } => min,
            })
            .sum::<f32>()
    };
    while needed(&columns) > width {
        let Some(ix) = columns
            .iter()
            .rposition(|c| !matches!(c.id.as_ref(), "name" | "status"))
        else {
            break;
        };
        columns.remove(ix);
    }
    columns
}

/// About how many mono characters fit the Name column, from the list's width at the last
/// layout: the flex columns share what the fixed ones leave, by weight. `None` before the first
/// layout.
fn name_chars(view: &ResourceListView, columns: &[ColumnDef], window: &Window) -> Option<usize> {
    let name = columns.iter().find(|c| c.id.as_ref() == "name")?;
    let scale = f32::from(window.rem_size()) / 16.0;
    let width = f32::from(view.scroll.0.borrow().base_handle.bounds().size.width) / scale;
    if width <= 0.0 {
        return None;
    }
    let name_width = match name.width {
        ColumnWidth::Fixed(width) => width,
        ColumnWidth::Flex { weight, min } => {
            let (fixed, weights) =
                columns
                    .iter()
                    .fold((0.0, 0.0), |(fixed, weights), c| match c.width {
                        ColumnWidth::Fixed(w) => (fixed + w, weights),
                        ColumnWidth::Flex { weight, .. } => (fixed, weights + weight),
                    });
            let free = (width - 32.0 - fixed).max(0.0);
            (free * weight / weights.max(f32::EPSILON)).max(min)
        }
    };
    // Cell padding, then 12 px mono at about 7.2 px a character.
    Some((((name_width - 8.0) / 7.2).floor().max(0.0)) as usize)
}

/// Small buttons in a cell; each dispatches its action for the row's object.
fn render_buttons(
    row: usize,
    def: &ColumnDef,
    buttons: Vec<CellButton>,
    target: kubyl_core::ResourceRef,
    colors: &Colors,
) -> AnyElement {
    h_flex()
        .gap(u(4.0))
        .overflow_hidden()
        .children(buttons.into_iter().enumerate().map(|(ix, button)| {
            let action = (button.action)(&target);
            let tooltip = button.tooltip.clone();
            if button.link {
                // The name of another object: accent text that opens it.
                return div()
                    .id(SharedString::from(format!("cell-{row}-{}-{ix}", def.id)))
                    .min_w_0()
                    .truncate()
                    .when(def.mono, |this| {
                        this.font_family(fonts::MONO).text_size(u(12.0))
                    })
                    .text_color(colors.accent)
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .child(button.label.clone())
                    .when_some(tooltip, |this, tooltip| {
                        this.tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                        })
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        window.dispatch_action(action.boxed_clone(), cx);
                    });
            }
            div()
                .id(SharedString::from(format!("cell-{row}-{}-{ix}", def.id)))
                .flex()
                .flex_none()
                .items_center()
                .gap(u(4.0))
                .h(u(20.0))
                .px(u(6.0))
                .rounded(u(5.0))
                .border_1()
                .border_color(if button.active {
                    colors.accent
                } else {
                    colors.border
                })
                .font_family(fonts::MONO)
                .text_size(u(11.5))
                .text_color(colors.text)
                .cursor_pointer()
                .hover(|s| s.bg(colors.hover))
                .when_some(button.icon.clone(), |this, icon| {
                    this.child(Icon::from_path(icon).size(12.0).color(if button.active {
                        colors.accent
                    } else {
                        colors.text_dim
                    }))
                })
                .child(button.label.clone())
                .when_some(tooltip, |this, tooltip| {
                    this.tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                    })
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    window.dispatch_action(action.boxed_clone(), cx);
                })
        }))
        .into_any_element()
}

fn render_cell(value: CellValue, def: &ColumnDef, colors: &Colors) -> AnyElement {
    let text = |content: SharedString| {
        div()
            .min_w_0()
            .truncate()
            .when(def.mono, |this| {
                this.font_family(fonts::MONO).text_size(u(12.0))
            })
            .child(content)
    };
    match value {
        CellValue::Text(content) => text(content).into_any_element(),
        CellValue::Tinted { label, tone } => text(label)
            .text_color(tone_color(tone, colors))
            .into_any_element(),
        CellValue::Status { label, tone } => StatusPill::new(label, tone).into_any_element(),
        CellValue::Usage { label, percent } => v_flex()
            .gap(u(3.0))
            .pr(u(12.0))
            .child(text(label))
            .child(ProgressBar::new(percent))
            .into_any_element(),
        CellValue::Buttons(buttons) => text(
            buttons
                .iter()
                .map(|b| b.label.to_string())
                .collect::<Vec<_>>()
                .join(" ")
                .into(),
        )
        .into_any_element(),
        CellValue::Empty => div()
            .font_family(fonts::MONO)
            .text_size(u(12.0))
            .text_color(colors.text_faint)
            .child("—")
            .into_any_element(),
    }
}

#[cfg(test)]
mod fit_tests {
    use super::*;

    fn col(id: &'static str, width: ColumnWidth) -> ColumnDef {
        ColumnDef::new(id, id, width)
    }

    #[test]
    fn narrow_lists_drop_whole_columns_from_the_right() {
        let columns = vec![
            col(
                "name",
                ColumnWidth::Flex {
                    weight: 1.0,
                    min: 180.0,
                },
            ),
            col("ready", ColumnWidth::Fixed(50.0)),
            col("status", ColumnWidth::Fixed(138.0)),
            col("restarts", ColumnWidth::Fixed(72.0)),
            col("node", ColumnWidth::Fixed(120.0)),
            col("age", ColumnWidth::Fixed(54.0)),
        ];
        let ids = |cols: Vec<ColumnDef>| cols.into_iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids(fit_columns(columns.clone(), 0.0)).len(), 6);
        assert_eq!(ids(fit_columns(columns.clone(), 700.0)).len(), 6);
        assert_eq!(
            ids(fit_columns(columns.clone(), 480.0)),
            ["name", "ready", "status", "restarts"]
        );
        assert_eq!(ids(fit_columns(columns, 100.0)), ["name", "status"]);
    }
}
