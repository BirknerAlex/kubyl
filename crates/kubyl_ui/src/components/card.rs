//! Grouped content: sections with their label outside the card, cards, key/value lists, issue
//! cards, empty states, underline tabs and quick-action tiles.

use gpui::{
    AnyElement, App, ClickEvent, ElementId, FontWeight, Hsla, IntoElement, ParentElement,
    RenderOnce, SharedString, Window, div, prelude::*,
};
use gpui_component::{h_flex, v_flex};
use kubyl_core::Tone;
use smallvec::SmallVec;

use crate::{ActiveColors, Colors, Icon, IconName, Selectable, fonts, sizes, tone_color, u};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A rounded card (`.card`): `surface-2`, a hairline, radius 10.
pub fn card(colors: &Colors) -> gpui::Div {
    v_flex()
        .w_full()
        .rounded(u(sizes::RADIUS_CARD))
        .bg(colors.surface)
        .border_1()
        .border_color(colors.border_variant)
        .overflow_hidden()
}

/// A [`card`] with the standard inner padding (12 × 11), for free content (not [`KvList`]s).
pub fn padded_card(colors: &Colors) -> gpui::Div {
    card(colors).px(u(12.0)).py(u(11.0)).gap(u(8.0))
}

/// A section label above a card (`.sec`): 11 px semibold `text-3`, sentence case, with an
/// optional count and trailing element (a link, a button).
#[derive(IntoElement)]
pub struct Section {
    id: ElementId,
    title: SharedString,
    count: Option<SharedString>,
    trailing: Option<AnyElement>,
    children: SmallVec<[AnyElement; 2]>,
}

impl Section {
    /// `id` scopes the selectable text inside; unique among sibling sections.
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            count: None,
            trailing: None,
            children: SmallVec::new(),
        }
    }

    pub fn count(mut self, count: impl ToString) -> Self {
        self.count = Some(count.to_string().into());
        self
    }

    pub fn trailing(mut self, element: impl IntoElement) -> Self {
        self.trailing = Some(element.into_any_element());
        self
    }
}

impl ParentElement for Section {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Section {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        v_flex()
            .id(self.id)
            .w_full()
            .gap(u(6.0))
            .child(
                h_flex()
                    .px(u(4.0))
                    .gap(u(6.0))
                    .text_size(u(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text_faint)
                    .child(self.title)
                    .when_some(self.count, |this, count| {
                        this.child(div().font_weight(FontWeight::NORMAL).child(count))
                    })
                    .child(div().flex_1())
                    .when_some(self.trailing, |this, el| {
                        this.child(div().font_weight(FontWeight::NORMAL).child(el))
                    }),
            )
            .children(self.children)
    }
}

/// Key/value rows in a card (`.card .kv`): labels in `text-3` at a fixed width, values
/// ellipsized. Build values with [`kv_text`], [`kv_mono`], [`kv_link`] or any element.
#[derive(IntoElement)]
pub struct KvList {
    label_width: f32,
    rows: Vec<(SharedString, AnyElement)>,
}

impl Default for KvList {
    fn default() -> Self {
        Self::new()
    }
}

impl KvList {
    pub fn new() -> Self {
        Self {
            label_width: 96.0,
            rows: Vec::new(),
        }
    }

    pub fn label_width(mut self, width: f32) -> Self {
        self.label_width = width;
        self
    }

    pub fn row(mut self, key: impl Into<SharedString>, value: impl IntoElement) -> Self {
        self.rows.push((key.into(), value.into_any_element()));
        self
    }

    /// Adds the row only when `value` is `Some`.
    pub fn row_opt(self, key: impl Into<SharedString>, value: Option<impl IntoElement>) -> Self {
        match value {
            Some(value) => self.row(key, value),
            None => self,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

impl RenderOnce for KvList {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let last = self.rows.len().saturating_sub(1);
        let width = self.label_width;
        card(colors)
            .text_size(u(12.0))
            .children(
                self.rows
                    .into_iter()
                    .enumerate()
                    .map(|(index, (key, value))| {
                        h_flex()
                            .min_h(u(30.0))
                            .px(u(11.0))
                            .py(u(6.0))
                            .gap(u(10.0))
                            .items_start()
                            .when(index < last, |this| {
                                this.border_b_1().border_color(colors.border_variant)
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .w(u(width))
                                    .text_color(colors.text_faint)
                                    .child(Selectable::new(
                                        SharedString::from(format!("kv-{index}-key")),
                                        key,
                                    )),
                            )
                            .child(
                                div()
                                    .id(("kv-value", index))
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(colors.text)
                                    .child(value),
                            )
                    }),
            )
    }
}

/// A selectable, ellipsized text value for a [`KvList`] row.
pub fn kv_text(id: impl Into<ElementId>, value: impl Into<SharedString>) -> AnyElement {
    div()
        .min_w_0()
        .truncate()
        .child(Selectable::new(id, value.into()))
        .into_any_element()
}

/// A selectable mono value (names, IPs, hashes) for a [`KvList`] row.
pub fn kv_mono(id: impl Into<ElementId>, value: impl Into<SharedString>) -> AnyElement {
    div()
        .min_w_0()
        .truncate()
        .font_family(fonts::MONO)
        .text_size(u(11.5))
        .child(Selectable::new(id, value.into()))
        .into_any_element()
}

/// An accent link (`.kv .v a`).
pub fn kv_link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    colors: &Colors,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .min_w_0()
        .truncate()
        .text_color(colors.accent)
        .cursor_pointer()
        .hover(|s| s.underline())
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_click(event, window, cx)
        })
        .child(label.into())
}

/// A problem, first in an inspector (`.issue`): title in the tone's color, an explanation, the
/// raw message in mono, then actions (small buttons).
#[derive(IntoElement)]
pub struct IssueCard {
    title: SharedString,
    tone: Tone,
    text: Option<SharedString>,
    message: Option<SharedString>,
    actions: SmallVec<[AnyElement; 3]>,
}

impl IssueCard {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            tone: Tone::Bad,
            text: None,
            message: None,
            actions: SmallVec::new(),
        }
    }

    /// `Tone::Bad` (default) or `Tone::Warning`.
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    pub fn text(mut self, text: impl Into<SharedString>) -> Self {
        self.text = Some(text.into());
        self
    }

    /// The raw message (exit reason, error), shown in mono.
    pub fn message(mut self, message: impl Into<SharedString>) -> Self {
        self.message = Some(message.into());
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }
}

impl RenderOnce for IssueCard {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let color = tone_color(self.tone, colors);
        let soft = soft_tone(self.tone, colors);
        v_flex()
            .id("issue-card")
            .w_full()
            .px(u(12.0))
            .py(u(11.0))
            .gap(u(8.0))
            .rounded(u(sizes::RADIUS_CARD))
            .bg(soft)
            .border_1()
            .border_color(color.opacity(0.22))
            .child(
                h_flex()
                    .gap(u(7.0))
                    .text_size(u(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(Icon::new(IconName::TriangleAlert).size(13.0).color(color))
                    .child(div().min_w_0().child(self.title)),
            )
            .when_some(self.text, |this, text| {
                this.child(
                    div()
                        .text_size(u(12.0))
                        .text_color(colors.text_muted)
                        .child(Selectable::new("issue-text", text)),
                )
            })
            .when_some(self.message, |this, message| {
                this.child(
                    div()
                        .px(u(9.0))
                        .py(u(7.0))
                        .rounded(u(6.0))
                        // A neutral well inside the tint (a dark overlay turns muddy in Paper).
                        .bg(colors.panel.opacity(0.7))
                        .border_1()
                        .border_color(color.opacity(0.18))
                        .font_family(fonts::MONO)
                        .text_size(u(11.5))
                        .text_color(colors.text)
                        .child(Selectable::new("issue-message", message)),
                )
            })
            .when(!self.actions.is_empty(), |this| {
                this.child(h_flex().gap(u(6.0)).flex_wrap().children(self.actions))
            })
    }
}

/// The soft tint behind a tone (badges, issue cards).
pub fn soft_tone(tone: Tone, colors: &Colors) -> Hsla {
    match tone {
        Tone::Good => colors.green_soft,
        Tone::Warning => colors.yellow_soft,
        Tone::Bad => colors.red_soft,
        Tone::Info => colors.grey_soft,
        Tone::Neutral | Tone::Muted => colors.hover,
    }
}

/// Centered: an icon, a title, a hint and an optional action.
#[derive(IntoElement)]
pub struct EmptyState {
    title: SharedString,
    icon: Option<IconName>,
    hint: Option<SharedString>,
    action: Option<AnyElement>,
}

impl EmptyState {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            icon: None,
            hint: None,
            action: None,
        }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl RenderOnce for EmptyState {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        v_flex()
            .size_full()
            .flex_1()
            .items_center()
            .justify_center()
            .p(u(24.0))
            .gap(u(6.0))
            .when_some(self.icon, |this, icon| {
                this.child(
                    div()
                        .mb(u(4.0))
                        .child(Icon::new(icon).size(20.0).color(colors.text_faint)),
                )
            })
            .child(
                div()
                    .text_size(u(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.text_muted)
                    .child(self.title),
            )
            .when_some(self.hint, |this, hint| {
                this.child(
                    div()
                        .max_w(u(360.0))
                        .text_center()
                        .text_size(u(12.0))
                        .text_color(colors.text_dim)
                        .child(hint),
                )
            })
            .when_some(self.action, |this, action| {
                this.child(div().mt(u(8.0)).child(action))
            })
    }
}

/// A row of underline tabs (`.tabs`); add [`UnderlineTab`]s.
pub fn underline_tabs(colors: &Colors) -> gpui::Div {
    h_flex()
        .flex_none()
        .w_full()
        .gap(u(2.0))
        .px(u(12.0))
        .overflow_hidden()
        .border_b_1()
        .border_color(colors.border_variant)
}

/// One underline tab (`.tab`): `text-3`, the selected one `text` with a 2 px accent underline,
/// an optional count in the tone's color.
#[derive(IntoElement)]
pub struct UnderlineTab {
    id: ElementId,
    label: SharedString,
    icon: Option<IconName>,
    count: Option<(SharedString, Tone)>,
    selected: bool,
    on_click: Option<ClickHandler>,
}

impl UnderlineTab {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            count: None,
            selected: false,
            on_click: None,
        }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// A count after the label; `Tone::Neutral` keeps it `text-3`.
    pub fn count(mut self, count: impl ToString, tone: Tone) -> Self {
        self.count = Some((count.to_string().into(), tone));
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }
}

impl RenderOnce for UnderlineTab {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let selected = self.selected;
        let hover = colors.text_muted;
        let fg = if selected {
            colors.text
        } else {
            colors.text_faint
        };
        v_flex()
            .id(self.id)
            .flex_none()
            .cursor_pointer()
            .child(
                h_flex()
                    .px(u(8.0))
                    .pt(u(8.0))
                    .pb(u(7.0))
                    .gap(u(5.0))
                    .text_size(u(12.5))
                    .text_color(fg)
                    .whitespace_nowrap()
                    .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
                    .when(!selected, |this| this.hover(move |s| s.text_color(hover)))
                    .when_some(self.icon, |this, icon| {
                        this.child(Icon::new(icon).size(12.0))
                    })
                    .child(self.label)
                    .when_some(self.count, |this, (count, tone)| {
                        let color = match tone {
                            Tone::Neutral | Tone::Muted => colors.text_faint,
                            tone => tone_color(tone, colors),
                        };
                        this.child(
                            div()
                                .text_size(u(10.5))
                                .font_weight(FontWeight::NORMAL)
                                .text_color(color)
                                .child(count),
                        )
                    }),
            )
            .child(
                div()
                    .mx(u(8.0))
                    .h(u(2.0))
                    .rounded(u(2.0))
                    .when(selected, |this| this.bg(colors.accent)),
            )
            .when_some(self.on_click, |this, on_click| this.on_click(on_click))
    }
}

/// A quick-action tile (`.act`): icon over a label, 50 px tall; lay them out in a 4-column
/// [`quick_actions`] grid.
#[derive(IntoElement)]
pub struct QuickAction {
    id: ElementId,
    icon: IconName,
    label: SharedString,
    keystroke: Option<SharedString>,
    disabled: bool,
    reason: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl QuickAction {
    pub fn new(id: impl Into<ElementId>, icon: IconName, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            icon,
            label: label.into(),
            keystroke: None,
            disabled: false,
            reason: None,
            on_click: None,
        }
    }

    /// Why the tile is disabled, shown in its tooltip (`Container hasn't started`).
    pub fn disabled_reason(mut self, reason: impl Into<SharedString>) -> Self {
        self.disabled = true;
        self.reason = Some(reason.into());
        self
    }

    /// The shortcut, shown in the tooltip.
    pub fn keystroke(mut self, keystroke: impl Into<SharedString>) -> Self {
        self.keystroke = Some(keystroke.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }
}

impl RenderOnce for QuickAction {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let hover = colors.hover;
        let label = self.label.clone();
        let keystroke = self.keystroke;
        let reason = self.reason.filter(|_| self.disabled);
        v_flex()
            .id(self.id)
            .flex_1()
            .min_w_0()
            // Tiles keep their size in wide panes (a full-width detail tab).
            .max_w(u(88.0))
            .h(u(50.0))
            .items_center()
            .justify_center()
            .gap(u(4.0))
            .rounded(u(sizes::RADIUS_CARD))
            .bg(colors.surface)
            .border_1()
            .border_color(colors.border_variant)
            .text_size(u(11.0))
            .text_color(colors.text_muted)
            .child(Icon::new(self.icon).size(15.0).color(colors.text))
            .child(div().truncate().child(self.label))
            .when(self.disabled, |this| this.opacity(0.45))
            .when(!self.disabled, |this| {
                this.cursor_pointer().hover(move |s| s.bg(hover))
            })
            .tooltip(move |window, cx| {
                let text = match (&reason, &keystroke) {
                    (Some(reason), _) => format!("{label}: {reason}"),
                    (None, Some(keys)) => format!("{label}  {}", crate::format_keystroke(keys)),
                    (None, None) => label.to_string(),
                };
                gpui_component::tooltip::Tooltip::new(text).build(window, cx)
            })
            .when_some(
                self.on_click.filter(|_| !self.disabled),
                |this, on_click| this.on_click(on_click),
            )
    }
}

/// The 4-column grid of [`QuickAction`] tiles.
pub fn quick_actions() -> gpui::Div {
    h_flex().w_full().gap(u(6.0))
}

/// Keeps the start and the end of `text` and puts `…` in the middle, so the distinguishing
/// suffix of a generated name (`payment-gateway-557f…x2kq9`) stays visible. Counts chars.
pub fn truncate_middle(text: &str, max_chars: usize) -> SharedString {
    let count = text.chars().count();
    if count <= max_chars || max_chars < 5 {
        return SharedString::from(text.to_string());
    }
    let keep = max_chars - 1;
    let tail = keep / 2;
    let head = keep - tail;
    let start: String = text.chars().take(head).collect();
    let end: String = text.chars().skip(count - tail).collect();
    SharedString::from(format!("{start}…{end}"))
}

#[cfg(test)]
mod tests {
    use super::truncate_middle;

    #[test]
    fn truncates_in_the_middle() {
        assert_eq!(truncate_middle("short", 10).as_ref(), "short");
        assert_eq!(
            truncate_middle("payment-gateway-557f6f85b4-x2kq9", 20).as_ref(),
            "payment-ga…5b4-x2kq9"
        );
        assert_eq!(truncate_middle("abcdefghij", 9).chars().count(), 9);
        assert_eq!(truncate_middle("äöüäöüäöü", 5).as_ref(), "äö…öü");
    }
}
