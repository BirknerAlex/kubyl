//! A small trend line (KPI tiles, the pod details usage section).

use gpui::{App, Hsla, IntoElement, RenderOnce, Window, canvas, point, prelude::*};
use kubyl_ui::u;

use crate::data::fit_limit;
use crate::paint::{fill_between, scaled, stroke, x_at, y_at};

/// Auto-scaled line (min..max of the values) with a light area fill, like the mockup's
/// `spark()`. Fewer than two values draw nothing.
///
/// With a [`limit`](Sparkline::limit) that usage comes near (see [`fit_limit`]), the scale runs
/// from zero to the limit (or the peak, if higher) and the limit is a dashed line, so the
/// distance to it reads at a glance.
#[derive(IntoElement)]
pub struct Sparkline {
    values: Vec<f64>,
    color: Hsla,
    fill: bool,
    height: f32,
    stroke: f32,
    zero_based: bool,
    limit: Option<(f64, Hsla)>,
}

impl Sparkline {
    pub fn new(values: Vec<f64>, color: Hsla) -> Self {
        Self {
            values,
            color,
            fill: true,
            height: 30.0,
            stroke: 1.5,
            zero_based: false,
            limit: None,
        }
    }

    /// Height in unscaled pixels (default 30).
    pub fn height(mut self, px: f32) -> Self {
        self.height = px;
        self
    }

    pub fn fill(mut self, fill: bool) -> Self {
        self.fill = fill;
        self
    }

    /// Scale from zero instead of the smallest value.
    pub fn zero_based(mut self) -> Self {
        self.zero_based = true;
        self
    }

    /// A limit to draw as a dashed line in `color` once the values come near it.
    pub fn limit(mut self, limit: Option<f64>, color: Hsla) -> Self {
        self.limit = limit.map(|limit| (limit, color));
        self
    }
}

/// Headroom above the limit line, so it doesn't sit on the top edge.
const LIMIT_HEADROOM: f64 = 1.08;

impl RenderOnce for Sparkline {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self {
            values,
            color,
            fill,
            height,
            stroke: width,
            zero_based,
            limit,
        } = self;
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if values.len() < 2 {
                    return;
                }
                let peak = values.iter().copied().fold(f64::MIN, f64::max);
                let limit =
                    limit.and_then(|(limit, color)| Some((limit, color, fit_limit(peak, limit)?)));
                let (min, max) = match limit {
                    Some((_, _, fit)) => (0.0, fit * LIMIT_HEADROOM),
                    None if zero_based => (0.0, peak),
                    None => (values.iter().copied().fold(f64::MAX, f64::min), peak),
                };
                let pad = scaled(window, 2.0);
                let points: Vec<_> = values
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        Some(point(
                            x_at(&bounds, i, values.len()),
                            y_at(&bounds, *v, min, max, pad),
                        ))
                    })
                    .collect();
                if fill {
                    let baseline: Vec<_> = (0..values.len())
                        .map(|i| point(x_at(&bounds, i, values.len()), bounds.bottom()))
                        .collect();
                    fill_between(&points, &baseline, color.opacity(0.12), window);
                }
                if let Some((limit, limit_color, _)) = limit {
                    let y = y_at(&bounds, limit, min, max, pad);
                    stroke(
                        &[
                            Some(point(bounds.left(), y)),
                            Some(point(bounds.right(), y)),
                        ],
                        limit_color,
                        scaled(window, 1.0),
                        Some(scaled(window, 3.0)),
                        window,
                    );
                }
                stroke(&points, color, scaled(window, width), None, window);
            },
        )
        .w_full()
        .h(u(height))
    }
}
