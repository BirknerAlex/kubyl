//! Time ranges (15m/1h/6h/24h/7d) and the segmented picker from the overview header.

use std::rc::Rc;

use gpui::{App, IntoElement, RenderOnce, SharedString, Window, div, prelude::*};
use kubyl_ui::{Segment, Segmented};

pub use kubyl_charts_core::time::TimeRange;

type OnChange = Rc<dyn Fn(TimeRange, &mut Window, &mut App)>;

/// The segmented `15m 1h 6h 24h 7d` control, drawn with the shared [`Segmented`].
#[derive(IntoElement)]
pub struct TimeRangePicker {
    id: SharedString,
    selected: TimeRange,
    disabled: bool,
    on_change: Option<OnChange>,
}

impl TimeRangePicker {
    pub fn new(id: impl Into<SharedString>, selected: TimeRange) -> Self {
        Self {
            id: id.into(),
            selected,
            disabled: false,
            on_change: None,
        }
    }

    /// Kept for callers: the shared segmented control has one size everywhere.
    pub fn compact(self) -> Self {
        self
    }

    /// Greyed out (no history source).
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_change(mut self, f: impl Fn(TimeRange, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for TimeRangePicker {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let disabled = self.disabled;
        div()
            .flex_none()
            .when(disabled, |this| this.opacity(0.5))
            .child(
                Segmented::new().children(TimeRange::ALL.into_iter().map(|range| {
                    let on_change = self.on_change.clone();
                    Segment::new(
                        SharedString::from(format!("{}-{}", self.id, range.label())),
                        range.label(),
                    )
                    .selected(range == self.selected && !disabled)
                    .when(!disabled, |this| {
                        this.on_click(move |_, window, cx| {
                            if let Some(on_change) = &on_change {
                                on_change(range, window, cx);
                            }
                        })
                    })
                })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_have_about_120_points() {
        assert_eq!(TimeRange::M15.step().as_secs(), 15);
        assert_eq!(TimeRange::H1.step().as_secs(), 30);
        assert_eq!(TimeRange::D7.step().as_secs(), 5040);
        assert_eq!(TimeRange::from_label("24h"), Some(TimeRange::H24));
        assert_eq!(TimeRange::from_label("2h"), None);
    }

    #[test]
    fn windows_end_now_in_15s_buckets() {
        let (start, end, step) = TimeRange::D7.window(1_000_017.0);
        assert_eq!(step, 5040.0);
        assert_eq!(end, 1_000_005.0);
        assert_eq!(end - start, 7.0 * 86_400.0);
        assert_eq!(TimeRange::D7.window(1_000_019.0), (start, end, step));
    }
}
