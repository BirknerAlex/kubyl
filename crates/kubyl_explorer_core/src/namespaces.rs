//! The namespace picker without the UI: pods per namespace, failing pods per namespace, and the
//! order and sections the picker lists namespaces in.

use std::borrow::Borrow;
use std::collections::HashMap;

use kubyl_resources_core::status::is_failing;
use serde_json::Value;

/// Pods per namespace, and how many of them are failing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PodCounts {
    pub total: HashMap<String, usize>,
    pub failing: HashMap<String, usize>,
}

/// The namespace of an object (`metadata.namespace`).
pub fn namespace_of(object: &Value) -> Option<&str> {
    object
        .pointer("/metadata/namespace")
        .and_then(|v| v.as_str())
}

impl PodCounts {
    /// Counts every pod of `objects` (names are enough: a metadata list does).
    pub fn count_total<'a, V: Borrow<Value> + 'a>(
        &mut self,
        objects: impl IntoIterator<Item = &'a V>,
    ) {
        for object in objects {
            let object = object.borrow();
            if let Some(ns) = namespace_of(object) {
                *self.total.entry(ns.to_string()).or_default() += 1;
            }
        }
    }

    /// Counts the failing pods of `objects`, which must be full pod objects (a status is needed).
    pub fn count_failing<'a, V: Borrow<Value> + 'a>(
        &mut self,
        objects: impl IntoIterator<Item = &'a V>,
    ) {
        for object in objects {
            let object = object.borrow();
            if is_failing("", "Pod", object)
                && let Some(ns) = namespace_of(object)
            {
                *self.failing.entry(ns.to_string()).or_default() += 1;
            }
        }
    }

    pub fn failing_in(&self, namespace: &str) -> usize {
        self.failing.get(namespace).copied().unwrap_or(0)
    }

    pub fn total_in(&self, namespace: &str) -> usize {
        self.total.get(namespace).copied().unwrap_or(0)
    }
}

/// The sections of the picker, in the order they are listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NamespaceSection {
    /// The namespaces the context shows now.
    Current,
    Pinned,
    /// Namespaces with failing pods, so problems aren't below the fold.
    Failing,
    Other,
}

impl NamespaceSection {
    pub fn title(self) -> &'static str {
        match self {
            Self::Current => "Current",
            Self::Pinned => "Pinned",
            Self::Failing => "Failing pods",
            Self::Other => "Namespaces",
        }
    }
}

/// The section a namespace is listed in: current wins over pinned, pinned over failing.
pub fn section_of(
    name: &str,
    current: &[String],
    pinned: impl Fn(&str) -> bool,
    counts: &PodCounts,
) -> NamespaceSection {
    if current.iter().any(|c| c == name) {
        NamespaceSection::Current
    } else if pinned(name) {
        NamespaceSection::Pinned
    } else if counts.failing.contains_key(name) {
        NamespaceSection::Failing
    } else {
        NamespaceSection::Other
    }
}

/// The names matching `query` (case-insensitive substring; empty matches all), the current
/// ones first, then pinned ones, then those with failing pods, each group in the listed order.
pub fn order(
    names: impl IntoIterator<Item = String>,
    query: &str,
    current: &[String],
    pinned: impl Fn(&str) -> bool,
    counts: &PodCounts,
) -> Vec<String> {
    let query = query.to_lowercase();
    let mut names: Vec<String> = names
        .into_iter()
        .filter(|n| query.is_empty() || n.to_lowercase().contains(&query))
        .collect();
    // Not a section sort: a current and pinned namespace comes before a current one that isn't.
    names.sort_by_key(|n| {
        (
            !current.contains(n),
            !pinned(n),
            !counts.failing.contains_key(n),
        )
    });
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pod(ns: &str, phase: &str) -> Value {
        json!({"metadata": {"namespace": ns, "name": "p"}, "status": {"phase": phase}})
    }

    #[test]
    fn counts_pods_and_failing_pods_per_namespace() {
        let pods = [pod("a", "Running"), pod("a", "Failed"), pod("b", "Running")];
        let mut counts = PodCounts::default();
        counts.count_total(&pods);
        counts.count_failing(&pods);
        assert_eq!(counts.total_in("a"), 2);
        assert_eq!(counts.total_in("b"), 1);
        assert_eq!(counts.failing_in("a"), 1);
        assert_eq!(counts.failing_in("b"), 0);
        assert_eq!(counts.total_in("none"), 0);
    }

    #[test]
    fn objects_without_a_namespace_are_not_counted() {
        let mut counts = PodCounts::default();
        counts.count_total([&json!({"metadata": {"name": "x"}})]);
        assert!(counts.total.is_empty());
    }

    #[test]
    fn order_puts_current_then_pinned_then_failing_first() {
        let mut counts = PodCounts::default();
        counts.failing.insert("broken".into(), 2);
        let names = ["alpha", "beta", "broken", "kube-system", "zeta"].map(String::from);
        let current = vec!["zeta".to_string()];
        let pinned = |n: &str| n == "kube-system";
        let ordered = order(names, "", &current, pinned, &counts);
        assert_eq!(ordered, ["zeta", "kube-system", "broken", "alpha", "beta"]);
        let sections: Vec<_> = ordered
            .iter()
            .map(|n| section_of(n, &current, pinned, &counts))
            .collect();
        assert_eq!(
            sections,
            [
                NamespaceSection::Current,
                NamespaceSection::Pinned,
                NamespaceSection::Failing,
                NamespaceSection::Other,
                NamespaceSection::Other
            ]
        );
    }

    #[test]
    fn order_filters_by_query_ignoring_case() {
        let names = ["Payments", "checkout", "pay-gw"].map(String::from);
        let ordered = order(names, "PAY", &[], |_| false, &PodCounts::default());
        assert_eq!(ordered, ["Payments", "pay-gw"]);
    }
}
