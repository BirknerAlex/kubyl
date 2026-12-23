//! What the graph is built from: the explorer's cached objects.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

use crate::model::CertSummary;

/// What reading one TLS Secret gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CertLookup {
    Found(CertSummary),
    /// No permission to read the Secret.
    Unreadable,
    /// Reading failed for another reason (the connection, the API); worth trying again.
    Failed(String),
    /// No Secret by that name.
    Missing,
    /// The Secret has no `tls.crt`.
    NoCertificate,
    /// `tls.crt` isn't a certificate.
    Invalid(String),
    /// The Secret isn't of type `kubernetes.io/tls`.
    WrongType(String),
}

/// The cached objects of one cluster. Secrets are metadata only; the certificates they hold
/// come as [`CertLookup`]s (derived fields, never the Secret).
#[derive(Clone, Debug, Default)]
pub struct Inputs {
    pub ingresses: Vec<Arc<Value>>,
    pub ingress_classes: Vec<Arc<Value>>,
    pub gateways: Vec<Arc<Value>>,
    pub gateway_classes: Vec<Arc<Value>>,
    /// `(kind, object)`: `HTTPRoute`, `GRPCRoute`, `TLSRoute`, `TCPRoute`, `UDPRoute`.
    pub routes: Vec<(String, Arc<Value>)>,
    pub reference_grants: Vec<Arc<Value>>,
    /// OpenShift `route.openshift.io/v1` Routes.
    pub openshift_routes: Vec<Arc<Value>>,
    pub services: Vec<Arc<Value>>,
    pub endpoint_slices: Vec<Arc<Value>>,
    pub pods: Vec<Arc<Value>>,
    pub deployments: Vec<Arc<Value>>,
    pub replica_sets: Vec<Arc<Value>>,
    pub stateful_sets: Vec<Arc<Value>>,
    pub daemon_sets: Vec<Arc<Value>>,
    /// Metadata only.
    pub secrets: Vec<Arc<Value>>,
    /// Whether the Secrets were listed at all (a missing Secret is only an error then).
    pub secrets_loaded: bool,
    pub certificates: Vec<Arc<Value>>,
    /// Issuers and ClusterIssuers.
    pub issuers: Vec<Arc<Value>>,
    pub challenges: Vec<Arc<Value>>,
    /// Namespaces (their labels select the source of a policy rule).
    pub namespaces: Vec<Arc<Value>>,
    /// NetworkPolicies.
    pub network_policies: Vec<Arc<Value>>,
    /// CiliumNetworkPolicies and CiliumClusterwideNetworkPolicies.
    pub cilium_policies: Vec<Arc<Value>>,
    /// `(namespace, name)` of a Secret → what its `tls.crt` showed.
    pub certs: HashMap<(String, String), CertLookup>,
}

/// What the graph starts from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// Every route of a namespace (or of the cluster) and what they are connected to.
    Namespace(Option<String>),
    /// One object and what it is connected to: an Ingress, a Gateway, a route, a Service, a
    /// workload, a Secret or a Certificate.
    Object {
        kind: String,
        namespace: Option<String>,
        name: String,
    },
}

/// Settings the build depends on.
#[derive(Clone, Debug)]
pub struct Options {
    /// Certificates with fewer days left are flagged.
    pub cert_warn_days: i64,
    /// Now, in Unix seconds (a parameter so tests are stable).
    pub now: i64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            cert_warn_days: 14,
            now: jiff::Timestamp::now().as_second(),
        }
    }
}
