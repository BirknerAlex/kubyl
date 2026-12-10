//! The volume histogram above the log stream: lines per time bucket, errors counted apart.

use jiff::{SignedDuration, Timestamp};

/// One bar: all lines in the bucket and how many of them are errors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bucket {
    pub lines: usize,
    pub errors: usize,
}

/// Lines over time, in equal buckets from `start` to `end`.
#[derive(Clone, Debug, PartialEq)]
pub struct Histogram {
    pub start: Timestamp,
    pub end: Timestamp,
    pub buckets: Vec<Bucket>,
}

/// Shortest span a histogram covers, so a few seconds of lines don't fill every bar.
const MIN_SPAN: SignedDuration = SignedDuration::from_secs(60);

impl Histogram {
    /// Buckets `lines` (timestamp, is an error) into `count` bars. Lines without a timestamp are
    /// skipped; `None` when no line has one.
    pub fn build(
        lines: impl Iterator<Item = (Option<Timestamp>, bool)> + Clone,
        count: usize,
    ) -> Option<Self> {
        let count = count.max(1);
        let (mut first, mut last): (Option<Timestamp>, Option<Timestamp>) = (None, None);
        for (ts, _) in lines.clone() {
            let Some(ts) = ts else { continue };
            first = Some(first.map_or(ts, |f| f.min(ts)));
            last = Some(last.map_or(ts, |l| l.max(ts)));
        }
        let (first, end) = (first?, last?);
        let start = if end.duration_since(first) < MIN_SPAN {
            end.checked_sub(MIN_SPAN).unwrap_or(first)
        } else {
            first
        };
        let span = end.duration_since(start).as_nanos().max(1);
        let mut buckets = vec![Bucket::default(); count];
        for (ts, error) in lines {
            let Some(ts) = ts else { continue };
            let offset = ts.duration_since(start).as_nanos().clamp(0, span);
            let ix = ((offset * count as i128) / span).min(count as i128 - 1) as usize;
            buckets[ix].lines += 1;
            if error {
                buckets[ix].errors += 1;
            }
        }
        Some(Self {
            start,
            end,
            buckets,
        })
    }

    /// When bucket `ix` starts.
    pub fn bucket_start(&self, ix: usize) -> Timestamp {
        let span = self.end.duration_since(self.start).as_nanos();
        let offset = span * ix as i128 / self.buckets.len().max(1) as i128;
        self.start
            .checked_add(SignedDuration::from_nanos(offset as i64))
            .unwrap_or(self.start)
    }

    /// The bucket a time falls into (clamped to the ends).
    pub fn bucket_of(&self, ts: Timestamp) -> usize {
        let span = self.end.duration_since(self.start).as_nanos().max(1);
        let offset = ts.duration_since(self.start).as_nanos().clamp(0, span);
        let count = self.buckets.len().max(1);
        ((offset * count as i128) / span).min(count as i128 - 1) as usize
    }

    /// The most lines in one bucket (at least 1).
    pub fn peak(&self) -> usize {
        self.buckets
            .iter()
            .map(|b| b.lines)
            .max()
            .unwrap_or(0)
            .max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Option<Timestamp> {
        Some(Timestamp::from_second(1_700_000_000 + secs).unwrap())
    }

    #[test]
    fn buckets_lines_and_errors() {
        let lines = [
            (at(0), false),
            (at(0), true),
            (None, true),
            (at(59), false),
            (at(120), true),
        ];
        let h = Histogram::build(lines.iter().copied(), 4).unwrap();
        assert_eq!(h.buckets.iter().map(|b| b.lines).sum::<usize>(), 4);
        assert_eq!(
            h.buckets[0],
            Bucket {
                lines: 2,
                errors: 1
            }
        );
        assert_eq!(
            h.buckets[3],
            Bucket {
                lines: 1,
                errors: 1
            }
        );
        assert_eq!(h.peak(), 2);
        assert_eq!(h.bucket_of(at(119).unwrap()), 3);
        assert_eq!(h.bucket_start(0), at(0).unwrap());
    }

    #[test]
    fn short_spans_cover_a_minute() {
        let lines = [(at(10), false), (at(12), false)];
        let h = Histogram::build(lines.iter().copied(), 60).unwrap();
        assert_eq!(h.end.duration_since(h.start), MIN_SPAN);
        assert_eq!((h.buckets[58].lines, h.buckets[59].lines), (1, 1));
    }

    #[test]
    fn nothing_without_timestamps() {
        assert!(Histogram::build([(None, false)].iter().copied(), 10).is_none());
    }
}
