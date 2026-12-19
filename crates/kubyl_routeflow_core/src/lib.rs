//! Route flow without the UI: the graph from a client through Ingress or Gateway API routes,
//! Services and workloads to the Pods, with the certificates that terminate TLS on the way and
//! (later) traffic numbers from the controller's metrics.
//!
//! The graph is built from objects the explorer already caches ([`Inputs`]); nothing here reads
//! the cluster. Secret *data* is never looked at beyond the public `tls.crt`, and only derived
//! fields of it (names, dates, issuer, fingerprint) enter the graph.

mod build;
pub mod certs;
mod inputs;
pub mod layout;
mod model;
pub mod policy;
pub mod settings;
pub mod stats;
mod text;
pub mod trace;

pub use build::build;
pub use inputs::{CertLookup, Inputs, Options, Start};
pub use layout::{Direction, Layout, LayoutOptions, layout, layout_with};
pub use model::{
    CertBadge, CertSummary, Edge, EdgeKind, Graph, Health, Issue, Kind, Node, NodeId,
    POLICY_BLOCKS, PathKind, PathRule, PodInfo, PolicyBadge, PolicySource, PolicyVerdict, Target,
    Weight, api_resource, kind_of_resource,
};
pub use text::to_text;
pub use trace::{
    Protocol, Trace, TraceMatch, TraceOptions, TraceQuery, to_text as trace_text, trace, trace_with,
};

#[cfg(test)]
mod tests;
