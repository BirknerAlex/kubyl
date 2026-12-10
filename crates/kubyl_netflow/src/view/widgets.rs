//! Small pieces of the Network Flows view (board 18).

use gpui::{AnyElement, App, Hsla, IntoElement, div, prelude::*};
use jiff::Timestamp;
use kubyl_core::{ClusterId, ResourceRef};
use kubyl_kube::ConnectionManager;
use kubyl_ui::{Colors, Icon, IconName, h_flex, u};

use crate::model::{PolicyRef, PolicySummary, Verdict};

/// The object behind a policy a backend named, when the cluster serves its kind.
pub fn policy_target(cluster: &ClusterId, policy: &PolicyRef, cx: &App) -> Option<ResourceRef> {
    let (groups, kind) = policy.api()?;
    let manager = ConnectionManager::try_global(cx)?;
    let discovery = manager.read(cx).cluster(cluster)?.discovery.as_ref()?;
    let info = groups.iter().find_map(|group| {
        discovery
            .preferred()
            .find(|r| r.gvk.group == *group && r.gvk.kind == kind)
    })?;
    let namespace = policy
        .namespace
        .as_ref()
        .filter(|_| info.namespaced)
        .map(|n| n.to_string());
    Some(ResourceRef::object(
        cluster.clone(),
        info.gvr.clone(),
        namespace,
        policy.name.to_string(),
    ))
}

pub fn verdict_color(verdict: Verdict, colors: &Colors) -> Hsla {
    match verdict {
        Verdict::Forwarded | Verdict::Redirected | Verdict::Translated => colors.green,
        Verdict::Dropped => colors.red,
        Verdict::NoReply => colors.yellow,
        Verdict::Error => colors.orange,
        Verdict::Audit => colors.purple,
        Verdict::Traced | Verdict::Unknown => colors.text_muted,
    }
}

/// The Policy column: tertiary text after a fixed 14 pt icon slot (a shield for named
/// denials, empty otherwise), so every row's text starts at the same x. Red stays on the
/// verdict.
pub fn policy_cell(summary: &PolicySummary, colors: &Colors) -> AnyElement {
    let slot = div().flex_none().w(u(14.0)).flex().items_center();
    let (slot, text) = match summary {
        PolicySummary::DeniedBy(_) => (
            slot.child(
                Icon::new(IconName::Shield)
                    .size(11.0)
                    .color(colors.text_faint),
            ),
            summary.text(),
        ),
        PolicySummary::None => (slot, "—".to_string()),
        _ => (slot, summary.text()),
    };
    h_flex()
        .min_w_0()
        .gap(u(4.0))
        .text_color(colors.text_faint)
        .child(slot)
        .child(div().min_w_0().truncate().child(text))
        .into_any_element()
}

/// `14:02:31.482` (local), with the date when it isn't today.
pub fn clock(time: Timestamp, today: jiff::civil::Date) -> String {
    let local = time.to_zoned(jiff::tz::TimeZone::system());
    if local.date() == today {
        local.strftime("%H:%M:%S%.3f").to_string()
    } else {
        local.strftime("%m-%d %H:%M:%S").to_string()
    }
}

/// `14:02:31` (local), with the date when it isn't today: a folded row's second.
pub fn clock_seconds(time: Timestamp, today: jiff::civil::Date) -> String {
    let local = time.to_zoned(jiff::tz::TimeZone::system());
    if local.date() == today {
        local.strftime("%H:%M:%S").to_string()
    } else {
        local.strftime("%m-%d %H:%M:%S").to_string()
    }
}

/// `Denied by`, from `denied by`.
pub fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// An aggregate's interval: `14:02:15–30`, `14:02:45–03:00` (the end as far as it differs).
pub fn interval(start: Timestamp, end: Timestamp, today: jiff::civil::Date) -> String {
    let zone = jiff::tz::TimeZone::system();
    let (a, b) = (start.to_zoned(zone.clone()), end.to_zoned(zone));
    let head = if a.date() == today {
        a.strftime("%H:%M:%S").to_string()
    } else {
        a.strftime("%m-%d %H:%M:%S").to_string()
    };
    let tail = if a.date() != b.date() || a.hour() != b.hour() {
        b.strftime("%H:%M:%S")
    } else if a.minute() != b.minute() {
        b.strftime("%M:%S")
    } else {
        b.strftime("%S")
    };
    format!("{head}–{tail}")
}

/// `14:02:31.482 · 12:02:31 UTC`, with the date.
pub fn local_and_utc(time: Timestamp) -> String {
    let local = time.to_zoned(jiff::tz::TimeZone::system());
    let utc = time.to_zoned(jiff::tz::TimeZone::UTC);
    format!(
        "{} · {} UTC",
        local.strftime("%Y-%m-%d %H:%M:%S%.3f"),
        utc.strftime("%H:%M:%S")
    )
}

/// `1.2 KB`, `3 B`.
pub fn bytes(value: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut amount = value as f64;
    let mut unit = 0;
    while amount >= 1024.0 && unit < UNITS.len() - 1 {
        amount /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        format!("{amount:.1} {}", UNITS[unit])
    }
}

/// `12,418`.
pub fn count(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `1 flow`, `3 flows`.
pub fn plural(value: usize, one: &str, many: &str) -> String {
    format!("{} {}", count(value), if value == 1 { one } else { many })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(count(12_418), "12,418");
        assert_eq!(count(999), "999");
        assert_eq!(count(1_000_000), "1,000,000");
        assert_eq!(plural(1, "flow", "flows"), "1 flow");
        assert_eq!(plural(2_000, "flow", "flows"), "2,000 flows");
        assert_eq!(bytes(592), "592 B");
        assert_eq!(bytes(31 * 1024), "31.0 KB");
    }
}
