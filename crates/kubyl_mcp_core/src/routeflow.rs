//! `route_flow`: the path traffic takes from a client to the Pods, for an Ingress, a Gateway API
//! route, a Service, a workload or a namespace, with what is broken on the way (a route not
//! accepted, a missing ReferenceGrant, a Service without endpoints, an expiring certificate)
//! and, when the controller's metrics are in Prometheus, traffic numbers.
//!
//! Read only. Of a TLS Secret only the public `tls.crt` is read here and only derived fields
//! (names, dates, issuer, fingerprint) leave this module; keys never do.

use kube::api::ListParams;
use kubyl_routeflow_core::settings::StatsWindow;
use kubyl_routeflow_core::{
    CertLookup, Inputs, Kind, Options, Start, build, certs, stats, to_text,
};
use serde_json::{Value, json};

use crate::inspect::{fetch, list, with_gaps};
use crate::tools::{ToolContext, str_arg};

/// The tools for `tools/list`.
pub fn definitions() -> Vec<Value> {
    vec![json!({
        "name": "route_flow",
        "description": "How traffic gets from a client to the Pods: Ingress, OpenShift Route or Gateway API route (HTTP, GRPC, TLS, TCP, UDP) → Service → workload → Pods, with the TLS certificates on the way, the NetworkPolicies and Cilium policies that select the Pods and whether they let the controller through, what is broken where, and traffic numbers when the controller's metrics are in Prometheus. Start from an object (`kind` and `name`: Ingress, Gateway, HTTPRoute…, Service, Deployment, Pod, Secret, Certificate) or from a namespace.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "kind": {"type": "string", "description": "Ingress, Gateway, HTTPRoute, GRPCRoute, TLSRoute, TCPRoute, UDPRoute, Route (OpenShift), Service, Deployment, StatefulSet, DaemonSet, ReplicaSet, Pod, Secret or Certificate. Leave out to show a whole namespace."},
                "name": {"type": "string", "description": "Name of the object (with `kind`)."},
                "namespace": {"type": "string", "description": "Default: the namespace Kubyl shows; none shows every namespace."},
                "protocol": {"type": "string", "description": "With `url`: auto (default; web traffic), http, grpc, tcp, udp or tls. A scheme in the URL (grpc://, tcp://, udp://, tls://) says the same."},
                "port": {"type": "integer", "description": "With `url`: the port asked for (a Gateway listener's port; 80 and 443 for Ingresses and Routes). Leave out to ignore ports."},
                "url": {"type": "string", "description": "A host name or URL (with a path) to look up in every namespace: which Ingress, Route or Gateway API route serves it, the path to the Pods, and what is wrong on it (including a blocking network policy). Other arguments are ignored."},
            },
            "required": [],
            "additionalProperties": false,
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false },
    })]
}

pub(crate) async fn call(
    context: &ToolContext,
    name: &str,
    args: &Value,
) -> Option<Result<String, String>> {
    (name == "route_flow").then_some(())?;
    Some(with_gaps(route_flow(context, args)).await)
}

/// The kind a user's word names (`svc`, `httproute`, `Deploy`).
fn kind_named(word: &str) -> Option<&'static str> {
    let w = word.to_ascii_lowercase();
    // The word itself, then without a plural ending (`ingresses`, `services`, `svcs`).
    [Some(w.as_str()), w.strip_suffix("es"), w.strip_suffix('s')]
        .into_iter()
        .flatten()
        .find_map(|w| {
            Some(match w {
                "ingress" | "ing" => "Ingress",
                "gateway" | "gw" => "Gateway",
                "httproute" => "HTTPRoute",
                "grpcroute" => "GRPCRoute",
                "tlsroute" => "TLSRoute",
                "tcproute" => "TCPRoute",
                "udproute" => "UDPRoute",
                "route" => "Route",
                "service" | "svc" => "Service",
                "deployment" | "deploy" | "dp" => "Deployment",
                "statefulset" | "sts" => "StatefulSet",
                "daemonset" | "ds" => "DaemonSet",
                "replicaset" | "rs" => "ReplicaSet",
                "pod" | "po" => "Pod",
                "secret" => "Secret",
                "certificate" | "cert" => "Certificate",
                _ => return None,
            })
        })
}

/// `protocol` and `port` of the arguments.
fn trace_options(args: &Value) -> Result<kubyl_routeflow_core::TraceOptions, String> {
    let protocol = match str_arg(args, "protocol") {
        Some(word) => kubyl_routeflow_core::Protocol::from_word(word).ok_or_else(|| {
            format!("`{word}` isn't a protocol. Use auto, http, grpc, tcp, udp or tls.")
        })?,
        None => kubyl_routeflow_core::Protocol::Auto,
    };
    let port = match args.get("port") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .and_then(|p| u16::try_from(p).ok())
                .filter(|p| *p > 0)
                .ok_or("`port` must be a number from 1 to 65535.")?,
        ),
    };
    Ok(kubyl_routeflow_core::TraceOptions { protocol, port })
}

async fn route_flow(context: &ToolContext, args: &Value) -> Result<String, String> {
    if context.client.is_none() {
        return Err(format!(
            "{} isn't connected in Kubyl.",
            context.cluster_name
        ));
    }
    let url = str_arg(args, "url").map(String::from);
    // Checked before the cluster is listed.
    let trace_options = trace_options(args)?;
    // A URL is looked up in every namespace.
    let namespace = if url.is_some() {
        None
    } else {
        str_arg(args, "namespace")
            .map(String::from)
            .or_else(|| context.namespace.clone())
    };
    // A URL is looked up in every namespace; what else is passed doesn't narrow it.
    let object = if url.is_some() {
        (None, None)
    } else {
        (str_arg(args, "kind"), str_arg(args, "name"))
    };
    let start = match object {
        (Some(kind), Some(name)) => {
            if namespace.is_none() {
                return Err(
                    "`namespace` is required with `kind` and `name` (no namespace is selected)."
                        .into(),
                );
            }
            let kind = kind_named(kind).ok_or_else(|| {
                format!("`{kind}` isn't something a flow can start from. Use Ingress, Gateway, a route kind (an OpenShift Route is `Route`), Service, a workload, Pod, Secret or Certificate.")
            })?;
            Start::Object {
                kind: kind.to_string(),
                // Cluster-scoped kinds don't exist here; everything else needs a namespace.
                namespace: namespace.clone(),
                name: name.to_string(),
            }
        }
        (Some(_), None) => return Err("`name` is required with `kind`.".into()),
        _ => Start::Namespace(namespace.clone()),
    };

    // Routes and Ingresses of one namespace; everything else cluster-wide (a backend or a
    // Gateway may live elsewhere, and a missing one must not look broken).
    let scoped = match &start {
        Start::Namespace(Some(ns)) => Some(ns.as_str()),
        _ => None,
    };
    let all = |kind: &'static str| list(context, kind, None, ListParams::default());
    let some = |kind: &'static str| list(context, kind, scoped, ListParams::default());
    let arcs = |v: Vec<Value>| v.into_iter().map(std::sync::Arc::new).collect::<Vec<_>>();
    let mut routes = Vec::new();
    for (kind, plural) in [
        ("HTTPRoute", "httproutes.gateway.networking.k8s.io"),
        ("GRPCRoute", "grpcroutes.gateway.networking.k8s.io"),
        ("TLSRoute", "tlsroutes.gateway.networking.k8s.io"),
        ("TCPRoute", "tcproutes.gateway.networking.k8s.io"),
        ("UDPRoute", "udproutes.gateway.networking.k8s.io"),
    ] {
        for route in some(plural).await {
            routes.push((kind.to_string(), std::sync::Arc::new(route)));
        }
    }
    let mut issuers = arcs(all("issuers.cert-manager.io").await);
    issuers.extend(arcs(all("clusterissuers.cert-manager.io").await));
    let mut cilium_policies = arcs(all("ciliumnetworkpolicies.cilium.io").await);
    cilium_policies.extend(arcs(
        all("ciliumclusterwidenetworkpolicies.cilium.io").await,
    ));
    let mut inputs = Inputs {
        ingresses: arcs(some("ingresses.networking.k8s.io").await),
        ingress_classes: arcs(all("ingressclasses.networking.k8s.io").await),
        gateways: arcs(all("gateways.gateway.networking.k8s.io").await),
        gateway_classes: arcs(all("gatewayclasses.gateway.networking.k8s.io").await),
        routes,
        reference_grants: arcs(all("referencegrants.gateway.networking.k8s.io").await),
        openshift_routes: arcs(some("routes.route.openshift.io").await),
        services: arcs(all("services").await),
        endpoint_slices: arcs(all("endpointslices.discovery.k8s.io").await),
        pods: arcs(all("pods").await),
        deployments: arcs(all("deployments.apps").await),
        replica_sets: arcs(all("replicasets.apps").await),
        stateful_sets: arcs(all("statefulsets.apps").await),
        daemon_sets: arcs(all("daemonsets.apps").await),
        certificates: arcs(all("certificates.cert-manager.io").await),
        issuers,
        challenges: arcs(all("challenges.acme.cert-manager.io").await),
        namespaces: arcs(all("namespaces").await),
        network_policies: arcs(all("networkpolicies.networking.k8s.io").await),
        cilium_policies,
        ..Inputs::default()
    };
    let options = Options::default();
    let mut graph = build(&inputs, &start, &options);

    // The TLS Secrets in the graph, one by one: the Secret is read here and dropped; only the
    // derived certificate summary is kept.
    let wanted: Vec<(String, String)> = graph
        .nodes
        .values()
        .filter(|n| n.kind == Kind::Secret)
        .map(|n| (n.namespace.clone().unwrap_or_default(), n.name.clone()))
        .collect();
    if !wanted.is_empty() {
        for (ns, name) in wanted {
            let lookup = match fetch(context, "secrets", Some(&ns), &name).await {
                // Only `tls.crt` is read; the Secret (with its key) is dropped right here.
                Ok(Some(secret)) => {
                    let found = certs::lookup(&secret);
                    drop(secret);
                    found
                }
                Ok(None) => CertLookup::Missing,
                // Only a refusal is "no permission"; anything else says what went wrong.
                Err(error) => lookup_failed(&error),
            };
            inputs.certs.insert((ns, name), lookup);
        }
        graph = build(&inputs, &start, &options);
    }

    if graph.is_empty() {
        return Ok("No Ingress or Gateway API route found here.".into());
    }
    if let Some(client) = &context.prometheus {
        let collected = stats::collect(client, &graph, StatsWindow::FiveMinutes).await;
        stats::apply(&mut graph, &collected);
    }
    if let Some(url) = url {
        let trace = kubyl_routeflow_core::trace_with(&graph, &url, &trace_options);
        return Ok(kubyl_routeflow_core::trace_text(&trace, &graph));
    }
    Ok(to_text(&graph))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_are_found_by_their_short_names() {
        assert_eq!(kind_named("svc"), Some("Service"));
        assert_eq!(kind_named("Ingresses"), Some("Ingress"));
        assert_eq!(kind_named("httproutes"), Some("HTTPRoute"));
        assert_eq!(kind_named("deploy"), Some("Deployment"));
        assert_eq!(kind_named("cert"), Some("Certificate"));
        assert_eq!(kind_named("node"), None);
    }

    #[test]
    fn the_tool_is_read_only() {
        let defs = definitions();
        assert_eq!(defs[0]["name"], "route_flow");
        assert_eq!(defs[0]["annotations"]["readOnlyHint"], true);
        assert_eq!(defs[0]["inputSchema"]["required"], json!([]));
    }
}

/// A failed Secret read: a refusal, or another reason.
fn lookup_failed(error: &str) -> CertLookup {
    let lower = error.to_lowercase();
    if lower.contains("forbidden") || lower.contains("403") || lower.contains("cannot get") {
        CertLookup::Unreadable
    } else {
        CertLookup::Failed(error.chars().take(120).collect())
    }
}
