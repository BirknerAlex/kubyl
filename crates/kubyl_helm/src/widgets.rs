//! Small pieces shared by the Helm views and dialogs (from phase 12's operators widgets).

use gpui::{
    AnyElement, App, ElementId, FontWeight, Hsla, IntoElement, SharedString, div, prelude::*,
};
use jiff::Timestamp;
use kubyl_core::{ColumnDef, ColumnWidth, Notification, NotificationCenter, Tone};
use kubyl_ui::{Colors, Icon, IconName, fonts, h_flex, sizes, u, v_flex};

use crate::present::{self, Line};

pub fn column_cell(def: &ColumnDef) -> gpui::Div {
    let cell = div().min_w_0().overflow_hidden().pr(u(8.0));
    match def.width {
        ColumnWidth::Fixed(width) => cell.flex_none().w(u(width)),
        ColumnWidth::Flex { weight, min } => {
            cell.flex_basis(u(0.0)).flex_grow(weight).min_w(u(min))
        }
    }
}

pub fn header(columns: &[ColumnDef], colors: &Colors) -> impl IntoElement {
    h_flex()
        .flex_none()
        .h(u(sizes::TABLE_HEADER))
        .px(u(16.0))
        .border_b_1()
        .border_color(colors.border_variant)
        .text_size(u(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.text_faint)
        .whitespace_nowrap()
        .overflow_hidden()
        .children(
            columns
                .iter()
                .map(|def| column_cell(def).child(def.title.clone())),
        )
}

pub fn row(
    id: impl Into<ElementId>,
    selected: bool,
    height: f32,
    colors: &Colors,
) -> gpui::Stateful<gpui::Div> {
    let hover = colors.hover;
    h_flex()
        .id(id.into())
        .relative()
        .w_full()
        .h(u(height))
        // A fixed-height row in a scrolling list must not shrink to fit: with more rows than
        // the viewport holds, flexbox would squeeze them and `overflow_hidden` clip their text.
        .flex_none()
        .px(u(16.0))
        .border_b_1()
        .border_color(colors.row_border)
        .whitespace_nowrap()
        .overflow_hidden()
        .text_size(u(sizes::UI_FONT))
        .text_color(colors.text)
        .map(|this| {
            if selected {
                // Selected rows (`tr.sel`): accent-soft background and a 2 px accent bar.
                this.bg(colors.accent_soft).child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(u(2.0))
                        .bg(colors.accent),
                )
            } else {
                this.hover(move |s| s.bg(hover))
            }
        })
}

/// A group row inside a list (`Waiting for approval · 2`).
pub fn group_row(id: impl Into<ElementId>, label: String, colors: &Colors) -> AnyElement {
    h_flex()
        .id(id.into())
        .w_full()
        .h(u(sizes::TABLE_HEADER))
        .px(u(16.0))
        .bg(colors.surface)
        .border_b_1()
        .border_color(colors.row_border)
        .text_size(u(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_muted)
        .child(label)
        .into_any_element()
}

/// The padded block of a details pane that holds [`kubyl_ui::Section`]s and other content.
pub fn plain_section() -> gpui::Div {
    v_flex().px(u(12.0)).pt(u(10.0)).pb(u(4.0)).gap(u(6.0))
}

/// Monospace text for a table cell.
pub fn mono(value: impl Into<SharedString>) -> AnyElement {
    div()
        .truncate()
        .font_family(fonts::MONO)
        .text_size(u(11.5))
        .child(value.into())
        .into_any_element()
}

/// A line with an icon: `✓ Kubernetes 1.30 meets minKubeVersion 1.25`.
pub fn note(
    icon: IconName,
    color: Hsla,
    text: impl Into<SharedString>,
    colors: &Colors,
) -> AnyElement {
    h_flex()
        .items_start()
        .gap(u(8.0))
        .py(u(2.0))
        .text_size(u(12.0))
        .child(
            div()
                .pt(u(1.0))
                .child(Icon::new(icon).size(13.0).color(color)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(colors.text_muted)
                .child(text.into()),
        )
        .into_any_element()
}

/// `2h 14m`, `19m`, `3d`.
pub fn ago(time: Option<Timestamp>) -> String {
    let Some(time) = time else {
        return String::new();
    };
    let seconds = Timestamp::now().duration_since(time).as_secs().max(0);
    kubyl_resources::format::human_duration(seconds)
}

/// Copies text and says so (never for Secret data unless the user asked for exactly that).
pub fn copy(text: String, what: &str, cx: &mut App) {
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
    NotificationCenter::push(cx, Notification::info(format!("Copied {what}.")));
}

/// Opens an `http(s)` URL in the system browser.
pub fn open_url(url: &str, cx: &mut App) {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return;
    }
    if let Err(err) = open::that_detached(url) {
        NotificationCenter::push(
            cx,
            Notification::error(format!("Couldn't open {url}: {err}")),
        );
    }
}

/// Highlighted YAML lines (values, manifests), for `uniform_list` rows.
pub fn yaml_line(number: usize, line: &Line, colors: &Colors) -> AnyElement {
    use present::Tone as T;
    h_flex()
        .h(u(20.0))
        .font_family(fonts::MONO)
        .text_size(u(12.5))
        .whitespace_nowrap()
        .child(
            div()
                .flex_none()
                .w(u(48.0))
                .pr(u(12.0))
                .flex()
                .justify_end()
                .text_color(colors.text_faint)
                .child(number.to_string()),
        )
        .children(line.iter().map(|span| {
            let color = match span.tone {
                T::Key => colors.red,
                T::Punct | T::Plain => colors.text_muted,
                T::Str => colors.green,
                T::Number | T::Bool | T::Null => colors.orange,
                T::Masked => colors.text_dim,
                T::Comment => colors.text_dim,
            };
            div()
                .flex_none()
                .text_color(color)
                .when(span.tone == T::Comment, |this| this.italic())
                .child(span.text.replace('\t', "    "))
        }))
        .into_any_element()
}

/// Dim small text.
pub fn muted(text: impl Into<SharedString>, colors: &Colors) -> AnyElement {
    div()
        .text_size(u(12.0))
        .text_color(colors.text_dim)
        .child(text.into())
        .into_any_element()
}

/// A section title inside a dialog (`Options`).
pub fn dialog_title(text: impl Into<SharedString>, colors: &Colors) -> AnyElement {
    div()
        .text_size(u(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_faint)
        .child(text.into())
        .into_any_element()
}

/// `1m 12s`.
pub fn elapsed(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

/// One revision in a history timeline (`.rv`): a status dot on a vertical line, `Rev 7 failed`
/// with its age, and a note under it. `current` boxes the entry; `last` ends the line.
/// The facts of one [`timeline_item`].
pub struct TimelineEntry {
    pub revision: u32,
    pub status: String,
    pub tone: Tone,
    pub when: String,
    pub note: Option<String>,
    /// The newest revision: boxed.
    pub current: bool,
    /// The oldest one shown: no line below it.
    pub last: bool,
}

pub fn timeline_item(
    id: impl Into<ElementId>,
    entry: TimelineEntry,
    colors: &Colors,
) -> gpui::Stateful<gpui::Div> {
    let TimelineEntry {
        revision,
        status,
        tone,
        when,
        note,
        current,
        last,
    } = entry;
    let color = match tone {
        Tone::Good => colors.green,
        Tone::Bad => colors.red,
        Tone::Warning => colors.yellow,
        _ => colors.grey,
    };
    // Only problems colour the text (failed, pending); deployed and superseded stay quiet.
    let status_color = match tone {
        Tone::Bad | Tone::Warning => color,
        _ => colors.text_muted,
    };
    h_flex()
        .id(id.into())
        .relative()
        .items_start()
        .gap(u(10.0))
        .pt(u(6.0))
        .pb(u(10.0))
        .when(!last, |this| {
            this.child(
                div()
                    .absolute()
                    .left(u(5.0))
                    .top(u(20.0))
                    .bottom(u(-6.0))
                    .w(u(1.5))
                    .bg(colors.border),
            )
        })
        .child(
            div()
                .flex_none()
                .mt(u(3.0))
                .size(u(12.0))
                .rounded_full()
                .border_2()
                .border_color(colors.panel)
                .bg(color),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .text_size(u(12.5))
                .when(current, |this| {
                    this.mt(u(-6.0))
                        .px(u(9.0))
                        .py(u(6.0))
                        .rounded(u(8.0))
                        .bg(colors.surface)
                        .border_1()
                        .border_color(colors.border_variant)
                })
                .child(
                    h_flex()
                        .gap(u(5.0))
                        .child(
                            div()
                                .flex_none()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Rev {revision}")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(u(11.5))
                                .text_color(status_color)
                                .child(status),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(u(11.5))
                                .text_color(colors.text_faint)
                                .child(when),
                        ),
                )
                .when_some(note, |this, note| {
                    this.child(
                        div()
                            .text_size(u(12.0))
                            .text_color(colors.text_faint)
                            .child(note),
                    )
                }),
        )
}
