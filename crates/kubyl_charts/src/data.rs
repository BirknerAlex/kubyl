//! Chart data and the pure math behind drawing it (scales, stacking, hover lookup).

use gpui::{Hsla, SharedString};
pub use kubyl_charts_core::data::*;

/// One series, aligned to [`ChartData::times`]. `None` is a gap (no sample at that time).
#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    /// Stable identity (namespace, pod…): legend toggles follow it across refreshes.
    pub id: SharedString,
    pub name: SharedString,
    pub color: Hsla,
    /// Drawn dashed; used for the folded "other" series.
    pub dashed: bool,
    pub values: Vec<Option<f64>>,
}

impl Series {
    pub fn new(
        id: impl Into<SharedString>,
        name: impl Into<SharedString>,
        color: Hsla,
        values: Vec<Option<f64>>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            color,
            dashed: false,
            values,
        }
    }

    pub fn dashed(mut self) -> Self {
        self.dashed = true;
        self
    }

    /// The newest value that isn't a gap.
    pub fn last(&self) -> Option<f64> {
        self.values.iter().rev().find_map(|v| *v)
    }
}

/// A reference line, e.g. a limit: drawn dashed across the plot and listed in the tooltip, but
/// never stacked, toggled, given a hover dot or counted as a series. It is only drawn (and the
/// axis only fitted to it) once usage comes near it, see [`fit_limit`].
#[derive(Clone, Debug, PartialEq)]
pub struct Reference {
    pub name: SharedString,
    pub color: Hsla,
    /// Aligned to [`ChartData::times`]; a limit can change over the range (replicas, resizes).
    pub values: Vec<Option<f64>>,
    /// Drawn however far usage is from it (e.g. 100 % on a share-of-limit chart, whose axis
    /// must always reach it).
    pub always: bool,
    /// Listed in the tooltip and legend (off when the series already say it, like a share).
    pub listed: bool,
}

impl Reference {
    pub fn new(name: impl Into<SharedString>, color: Hsla, values: Vec<Option<f64>>) -> Self {
        Self {
            name: name.into(),
            color,
            values,
            always: false,
            listed: true,
        }
    }

    pub fn always(mut self) -> Self {
        self.always = true;
        self
    }

    pub fn unlisted(mut self) -> Self {
        self.listed = false;
        self
    }

    /// Whether the line is drawn next to `usage` (one value per timestamp, see [`usage_at`]):
    /// usage reached [`LIMIT_REVEAL`] of the limit at the same timestamp. A limit that was
    /// lowered or raised over the range is compared sample by sample, not peak to peak.
    pub fn shown(&self, usage: &[Option<f64>]) -> bool {
        self.always || peak_share(usage, &self.values).is_some_and(|share| share >= LIMIT_REVEAL)
    }

    /// The same value at every timestamp.
    pub fn constant(name: impl Into<SharedString>, color: Hsla, value: f64, len: usize) -> Self {
        Self::new(name, color, vec![Some(value); len])
    }

    /// The highest value (what the axis must fit).
    pub fn peak(&self) -> Option<f64> {
        self.values
            .iter()
            .flatten()
            .copied()
            .filter(|v| v.is_finite())
            .reduce(f64::max)
    }

    /// The newest value that isn't a gap.
    pub fn last(&self) -> Option<f64> {
        self.values.iter().rev().find_map(|v| *v)
    }
}

/// Aligned samples: every series has one value (or gap) per timestamp.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChartData {
    /// Unix seconds, ascending.
    pub times: Vec<f64>,
    pub series: Vec<Series>,
    /// Limits drawn over the series.
    pub references: Vec<Reference>,
}

impl ChartData {
    pub fn is_empty(&self) -> bool {
        self.times.is_empty()
            || self
                .series
                .iter()
                .all(|s| s.values.iter().all(Option::is_none))
    }
}

/// Running sums of the visible series, bottom to top, for stacked areas. Gaps count as zero.
pub fn stack(series: &[&Series], len: usize) -> Vec<Vec<f64>> {
    let mut totals = vec![0.0; len];
    series
        .iter()
        .map(|s| {
            for (i, total) in totals.iter_mut().enumerate() {
                *total += s.values.get(i).copied().flatten().unwrap_or(0.0);
            }
            totals.clone()
        })
        .collect()
}

/// The usage a chart shows at each timestamp: the stack total for stacked areas, else the highest
/// series. `None` where no series has a sample.
pub fn usage_at(series: &[&Series], len: usize, stacked: bool) -> Vec<Option<f64>> {
    let stacked_totals = stacked.then(|| stack(series, len).pop().unwrap_or_default());
    (0..len)
        .map(|i| {
            let mut samples = series
                .iter()
                .filter_map(|s| s.values.get(i).copied().flatten());
            match &stacked_totals {
                Some(totals) => samples.next().and(totals.get(i).copied()),
                None => samples.reduce(f64::max),
            }
        })
        .collect()
}

/// Largest value to fit on the y axis: per point for lines, the stack total for stacked areas.
pub fn max_value(series: &[&Series], len: usize, stacked: bool) -> f64 {
    if stacked {
        stack(series, len)
            .last()
            .map(|top| top.iter().copied().fold(0.0, f64::max))
            .unwrap_or(0.0)
    } else {
        series
            .iter()
            .flat_map(|s| s.values.iter().flatten().copied())
            .fold(0.0, f64::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_samples_to_the_grid() {
        let values = align(
            &[(0.0, 1.0), (31.0, 2.0), (90.0, 4.0), (500.0, 9.0)],
            0.0,
            90.0,
            30.0,
        );
        assert_eq!(values, vec![Some(1.0), Some(2.0), None, Some(4.0)]);
        assert_eq!(grid(0.0, 90.0, 30.0), vec![0.0, 30.0, 60.0, 90.0]);
        assert!(align(&[], 10.0, 0.0, 5.0).is_empty());
    }

    #[test]
    fn nice_maxima() {
        assert_eq!(nice_max(0.0), 1.0);
        assert_eq!(nice_max(0.83), 1.0);
        assert_eq!(nice_max(1.2), 2.0);
        assert_eq!(nice_max(2.2), 2.5);
        assert_eq!(nice_max(3.0), 5.0);
        assert_eq!(nice_max(7.5), 10.0);
        assert_eq!(nice_max(250.0), 250.0);
        assert_eq!(nice_max(1.5e9), 2e9);
        let gi = 1024.0 * 1024.0 * 1024.0;
        assert_eq!(nice_max_binary(1.4 * gi), 2.0 * gi);
        assert_eq!(nice_max_binary(0.3 * gi), 500.0 * 1024.0 * 1024.0);
        assert_eq!(nice_max_binary(0.5), 0.5);
    }

    #[test]
    fn stacks_and_maxima() {
        let a = Series::new("a", "a", Hsla::default(), vec![Some(1.0), None, Some(3.0)]);
        let b = Series::new(
            "b",
            "b",
            Hsla::default(),
            vec![Some(2.0), Some(2.0), Some(1.0)],
        );
        assert_eq!(
            stack(&[&a, &b], 3),
            vec![vec![1.0, 0.0, 3.0], vec![3.0, 2.0, 4.0]]
        );
        assert_eq!(max_value(&[&a, &b], 3, true), 4.0);
        assert_eq!(max_value(&[&a, &b], 3, false), 3.0);
        assert_eq!(a.last(), Some(3.0));
    }

    #[test]
    fn limits_show_once_usage_comes_near() {
        let mi = 1024.0 * 1024.0;
        // 50Mi of 2Gi: the line would flatten the curve, so it stays off.
        assert_eq!(fit_limit(50.0 * mi, 2048.0 * mi), None);
        // 600Mi of 2Gi: the axis fits the limit.
        assert_eq!(fit_limit(600.0 * mi, 2048.0 * mi), Some(2048.0 * mi));
        // Above the limit (CPU averages can't, memory briefly can): the peak sets the axis.
        assert_eq!(fit_limit(1.2, 1.0), Some(1.2));
        assert_eq!(fit_limit(0.25, 1.0), Some(1.0));
        assert_eq!(fit_limit(0.0, 1.0), None);
        assert_eq!(fit_limit(1.0, 0.0), None);
        assert_eq!(fit_limit(1.0, f64::NAN), None);
        assert_eq!(fit_limit(f64::NAN, 1.0), None);
        assert_eq!(limit_share(0.4, 0.5), Some(0.8));
        assert_eq!(limit_share(0.4, 0.0), None);

        let r = Reference::new("limit", Hsla::default(), vec![None, Some(2.0), Some(1.0)]);
        assert_eq!(r.peak(), Some(2.0));
        assert_eq!(r.last(), Some(1.0));
        assert_eq!(
            Reference::constant("limit", Hsla::default(), 1.0, 2).values,
            [Some(1.0), Some(1.0)]
        );
        assert_eq!(
            Reference::new("x", Hsla::default(), vec![None]).peak(),
            None
        );

        // Shown once usage reaches 25 % of the limit, or always (100 % on a share chart).
        let usage = |a: f64, b: f64| [None, Some(a), Some(b)];
        assert!(!r.shown(&usage(0.4, 0.2)) && r.shown(&usage(0.2, 0.5)));
        // A limit lowered from 10 to 1: the newest sample is at 90 %, though the usage peak
        // is only 9 % of the limit's peak.
        let lowered = Reference::new("limit", Hsla::default(), vec![Some(10.0), Some(1.0)]);
        assert!(lowered.shown(&[Some(0.1), Some(0.9)]));
        let hundred = Reference::constant("limit", Hsla::default(), 1.0, 2);
        let low = [Some(0.1), Some(0.1)];
        assert!(!hundred.shown(&low) && hundred.clone().always().shown(&low));
        assert!(hundred.listed && !hundred.unlisted().listed);

        // A limit raised from 2 to 20 mid-range: 1.8 of 2 was the closest call, not 2.5 of 20.
        let usage = [Some(1.8), None, Some(2.5)];
        let limit = [Some(2.0), Some(20.0), Some(20.0)];
        assert_eq!(peak_share(&usage, &limit), Some(0.9));
        assert_eq!(peak_share(&[None], &[Some(1.0)]), None);
        assert_eq!(share_percent(0.996), 100.0);
        assert_eq!(share_percent(0.796), 80.0);
    }

    #[test]
    fn nearest_timestamp() {
        let times = [0.0, 10.0, 20.0, 30.0];
        assert_eq!(nearest_index(&times, 0.0), Some(0));
        assert_eq!(nearest_index(&times, 0.4), Some(1));
        assert_eq!(nearest_index(&times, 0.6), Some(2));
        assert_eq!(nearest_index(&times, 2.0), Some(3));
        assert_eq!(nearest_index(&[], 0.5), None);
    }

    #[test]
    fn folds_small_series_into_other() {
        let s = |name: &str, v: f64| (SharedString::from(name.to_string()), vec![Some(v), None]);
        let (top, other) = top_n(vec![s("a", 1.0), s("b", 5.0), s("c", 3.0), s("d", 2.0)], 2);
        let names: Vec<&str> = top.iter().map(|(n, _)| n.as_ref()).collect();
        assert_eq!(names, ["b", "c"]);
        assert_eq!(other, Some(vec![Some(3.0), None]));
        let (top, other) = top_n(vec![s("a", 1.0)], 4);
        assert_eq!(top.len(), 1);
        assert_eq!(other, None);
    }
}
