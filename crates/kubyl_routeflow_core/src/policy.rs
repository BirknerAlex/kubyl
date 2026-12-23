//! NetworkPolicies and Cilium policies on the way to the Pods: which of them select a Pod group,
//! and whether any lets the controller that sends the traffic through.
//!
//! This reads the policy objects, not the traffic: it says what the rules allow. Where the rules
//! can't be judged from the objects (CIDR rules, L7 rules, controller Pods that can't be found),
//! the answer is "unsure", never "blocked".

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::Value;

use crate::inputs::Inputs;
use crate::model::{
    Edge, EdgeKind, Graph, Health, Kind, Node, NodeId, POLICY_BLOCKS, PolicyBadge, PolicySource,
    PolicyVerdict,
};

pub(crate) type Labels = BTreeMap<String, String>;

fn labels_at(v: &Value, pointer: &str) -> Labels {
    v.pointer(pointer)
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn text<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

/// Cilium prefixes label keys with their source (`k8s:app`, `any:app`).
fn plain_key(key: &str) -> &str {
    key.strip_prefix("k8s:")
        .or_else(|| key.strip_prefix("any:"))
        .unwrap_or(key)
}

/// `matchLabels` and `matchExpressions`; an empty selector matches everything.
pub fn selector_matches(selector: &Value, labels: &Labels) -> bool {
    if let Some(wanted) = selector.get("matchLabels").and_then(Value::as_object) {
        for (key, value) in wanted {
            if labels.get(plain_key(key)).map(String::as_str) != value.as_str() {
                return false;
            }
        }
    }
    if let Some(expressions) = selector.get("matchExpressions").and_then(Value::as_array) {
        for expression in expressions {
            let key = plain_key(text(expression, "/key"));
            let values: Vec<&str> = expression
                .get("values")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let have = labels.get(key).map(String::as_str);
            let ok = match text(expression, "/operator") {
                "In" => have.is_some_and(|h| values.contains(&h)),
                "NotIn" => have.is_none_or(|h| !values.contains(&h)),
                "Exists" => have.is_some(),
                "DoesNotExist" => have.is_none(),
                _ => false,
            };
            if !ok {
                return false;
            }
        }
    }
    true
}

/// Who sends the traffic.
#[derive(Clone, Debug)]
enum Source {
    /// The Pods of the controller (or of the Gateway's proxy).
    Pods(Vec<Peer>),
    /// Cilium's own Ingress and Gateway proxy: a policy sees the `ingress` entity.
    CiliumIngress,
    /// The controller's Pods aren't there to be found.
    Unknown,
}

#[derive(Clone, Debug)]
struct Peer {
    namespace: String,
    labels: Labels,
}

/// A source of traffic: its name, what sends it, and the Ingresses, Gateways or Routes it
/// carries traffic for.
type SourceOf = (String, Source, Vec<NodeId>);

/// A destination port of the Service's Pods.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Port {
    Number(u32),
    /// A named port that no container declares.
    Named(String),
}

/// One policy that selects a Pod and the verdict it gives for one source.
#[derive(Default)]
struct Judgement {
    /// Policies that select the Pod for ingress.
    selecting: BTreeSet<NodeId>,
    allowed_by: BTreeSet<NodeId>,
    denied_by: BTreeSet<NodeId>,
    /// A deny rule that might match (a CIDR, a requirement): it beats any allow.
    deny_unsure: bool,
    /// Something that can't be judged took part.
    unsure: Vec<&'static str>,
}

struct Context<'a> {
    inputs: &'a Inputs,
    namespaces: HashMap<String, Labels>,
    /// A policy's node id → how it reads.
    policies: Vec<PolicyRef<'a>>,
}

struct PolicyRef<'a> {
    id: NodeId,
    kind: PolicyKind,
    namespace: Option<String>,
    object: &'a Value,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PolicyKind {
    Kubernetes,
    Cilium,
}

/// Adds what the policies say to every Pod group of the graph: a badge on the group, a problem
/// when nothing lets the controller through, and the policies themselves as nodes under it
/// (which the view draws on request).
/// The labels of a Namespace, when its object is among the inputs (with the name label the API
/// server sets).
pub(crate) fn namespace_labels(inputs: &Inputs, name: &str) -> Option<Labels> {
    let object = inputs
        .namespaces
        .iter()
        .find(|n| text(n, "/metadata/name") == name)?;
    let mut labels = labels_at(object, "/metadata/labels");
    labels
        .entry("kubernetes.io/metadata.name".into())
        .or_insert_with(|| name.to_string());
    Some(labels)
}

pub fn apply(graph: &mut Graph, inputs: &Inputs) {
    if inputs.network_policies.is_empty() && inputs.cilium_policies.is_empty() {
        return;
    }
    let mut namespaces: HashMap<String, Labels> = inputs
        .namespaces
        .iter()
        .map(|n| {
            (
                text(n, "/metadata/name").to_string(),
                labels_at(n, "/metadata/labels"),
            )
        })
        .collect();
    // The API server sets this label; objects fetched without it still select by name.
    for (name, labels) in &mut namespaces {
        labels
            .entry("kubernetes.io/metadata.name".into())
            .or_insert_with(|| name.clone());
    }
    let mut policies = Vec::new();
    for policy in &inputs.network_policies {
        let (ns, name) = (
            text(policy, "/metadata/namespace"),
            text(policy, "/metadata/name"),
        );
        policies.push(PolicyRef {
            id: format!("np/{ns}/{name}"),
            kind: PolicyKind::Kubernetes,
            namespace: Some(ns.to_string()),
            object: policy,
        });
    }
    for policy in &inputs.cilium_policies {
        let ns = text(policy, "/metadata/namespace");
        let name = text(policy, "/metadata/name");
        let (id, namespace) = if ns.is_empty() {
            (format!("ccnp/{name}"), None)
        } else {
            (format!("cnp/{ns}/{name}"), Some(ns.to_string()))
        };
        policies.push(PolicyRef {
            id,
            kind: PolicyKind::Cilium,
            namespace,
            object: policy,
        });
    }
    let ctx = Context {
        inputs,
        namespaces,
        policies,
    };

    let groups: Vec<NodeId> = graph
        .nodes
        .values()
        .filter(|n| n.kind == Kind::Pods)
        .map(|n| n.id.clone())
        .collect();
    let mut new_nodes: Vec<Node> = Vec::new();
    let mut new_edges: Vec<Edge> = Vec::new();
    for id in groups {
        let Some(group) = graph.node(&id) else {
            continue;
        };
        let namespace = group.namespace.clone().unwrap_or_default();
        let pods: Vec<&Value> = group
            .pods
            .iter()
            .filter_map(|p| {
                inputs.pods.iter().map(|o| o.as_ref()).find(|o| {
                    text(o, "/metadata/namespace") == namespace
                        && text(o, "/metadata/name") == p.name
                })
            })
            .collect();
        if pods.is_empty() {
            continue;
        }
        let (sources, ports) = upstream(graph, &id, &ctx);
        let mut selecting: BTreeSet<NodeId> = BTreeSet::new();
        let mut worst = PolicyVerdict::Open;
        let mut says: Vec<String> = Vec::new();
        let mut unsure: BTreeSet<&'static str> = BTreeSet::new();
        let mut per_source: Vec<PolicySource> = Vec::new();
        for (source_name, source, source_nodes) in &sources {
            let mut allowed: BTreeSet<NodeId> = BTreeSet::new();
            let mut verdict = PolicyVerdict::Open;
            for pod in &pods {
                let j = judge(&ctx, pod, &namespace, source, &ports);
                selecting.extend(j.selecting.iter().cloned());
                unsure.extend(j.unsure.iter().copied());
                let v = if !j.denied_by.is_empty() {
                    PolicyVerdict::Blocks
                } else if j.deny_unsure {
                    PolicyVerdict::Unsure
                } else if j.selecting.is_empty() {
                    PolicyVerdict::Open
                } else if !j.allowed_by.is_empty() {
                    PolicyVerdict::Allows
                } else if j.unsure.is_empty() {
                    PolicyVerdict::Blocks
                } else {
                    PolicyVerdict::Unsure
                };
                allowed.extend(j.allowed_by);
                verdict = merge(verdict, v);
            }
            match verdict {
                PolicyVerdict::Blocks => says.push(format!("blocked from {source_name}")),
                PolicyVerdict::Unsure => says.push(format!("unsure for {source_name}")),
                PolicyVerdict::Allows => says.push(format!("allows {source_name}")),
                PolicyVerdict::Open => {}
            }
            worst = merge(worst, verdict);
            per_source.push(PolicySource {
                name: source_name.clone(),
                nodes: source_nodes.clone(),
                verdict,
            });
        }
        if sources.is_empty() {
            // Nothing to judge against: only say which policies select the Pods.
            for pod in &pods {
                selecting.extend(judge(&ctx, pod, &namespace, &Source::Unknown, &ports).selecting);
            }
            if !selecting.is_empty() {
                worst = PolicyVerdict::Unsure;
            }
        }
        if selecting.is_empty() {
            continue;
        }
        says.sort();
        says.dedup();
        let text_line = format!(
            "{} {}: {}",
            selecting.len(),
            if selecting.len() == 1 {
                "policy"
            } else {
                "policies"
            },
            if says.is_empty() {
                "select these Pods".to_string()
            } else {
                says.join(", ")
            }
        );
        let node = graph.node_mut(&id).expect("the group is in the graph");
        node.policy = Some(PolicyBadge {
            verdict: worst,
            text: text_line.clone(),
            policies: selecting.len(),
            sources: per_source,
        });
        node.fact("Network policy", text_line);
        match worst {
            PolicyVerdict::Blocks => {
                let who: Vec<&str> = says
                    .iter()
                    .filter_map(|s| s.strip_prefix("blocked from "))
                    .collect();
                node.issue(
                    Health::Broken,
                    format!("{POLICY_BLOCKS} {} to these Pods", who.join(", ")),
                );
            }
            PolicyVerdict::Unsure if !unsure.is_empty() => {
                node.fact(
                    "Network policy note",
                    format!(
                        "can't be judged from the objects: {}",
                        unsure.iter().copied().collect::<Vec<_>>().join(", ")
                    ),
                );
            }
            _ => {}
        }
        for pid in &selecting {
            let Some(policy) = ctx.policies.iter().find(|p| &p.id == pid) else {
                continue;
            };
            if !new_nodes.iter().any(|n| &n.id == pid) {
                new_nodes.push(policy_node(policy));
            }
            new_edges.push(Edge::new(&id, pid, EdgeKind::Guards).label("selects"));
        }
    }
    for node in new_nodes {
        graph.nodes.entry(node.id.clone()).or_insert(node);
    }
    for edge in new_edges {
        graph.connect(edge);
    }
}

fn merge(a: PolicyVerdict, b: PolicyVerdict) -> PolicyVerdict {
    let rank = |v| match v {
        PolicyVerdict::Blocks => 3,
        PolicyVerdict::Unsure => 2,
        PolicyVerdict::Allows => 1,
        PolicyVerdict::Open => 0,
    };
    if rank(b) > rank(a) { b } else { a }
}

/// The sources that send traffic to a Pod group (the controllers upstream of it, named) and the
/// ports of the Service(s) in front of it.
fn upstream(graph: &Graph, id: &str, ctx: &Context) -> (Vec<SourceOf>, Vec<Port>) {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut queue = vec![id];
    let mut sources: Vec<SourceOf> = Vec::new();
    let mut services: Vec<&Node> = Vec::new();
    while let Some(next) = queue.pop() {
        if !seen.insert(next) {
            continue;
        }
        let Some(node) = graph.node(next) else {
            continue;
        };
        match node.kind {
            Kind::Ingress | Kind::Gateway => {
                add_source(&mut sources, source_of(node, ctx), &node.id);
                continue;
            }
            // An OpenShift Route is its own way in; the Gateway API's routes sit below a Gateway.
            Kind::Route if node.controller.as_deref() == Some(crate::build::OPENSHIFT_ROUTER) => {
                add_source(&mut sources, source_of(node, ctx), &node.id);
                continue;
            }
            Kind::Service => services.push(node),
            _ => {}
        }
        queue.extend(
            graph
                .edges
                .iter()
                .filter(|e| e.to == next && e.kind != EdgeKind::Guards)
                .map(|e| e.from.as_str()),
        );
    }
    let mut ports: Vec<Port> = Vec::new();
    for service in services {
        let ns = service.namespace.as_deref().unwrap_or("");
        let Some(object) = ctx.inputs.services.iter().find(|s| {
            text(s, "/metadata/namespace") == ns && text(s, "/metadata/name") == service.name
        }) else {
            continue;
        };
        for port in object
            .pointer("/spec/ports")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let target = port.get("targetPort").or_else(|| port.get("port"));
            let resolved = match target {
                Some(Value::Number(n)) => n.as_u64().map(|n| Port::Number(n as u32)),
                Some(Value::String(name)) => Some(
                    named_port(ctx.inputs, ns, object, name)
                        .map(Port::Number)
                        .unwrap_or_else(|| Port::Named(name.clone())),
                ),
                _ => None,
            };
            if let Some(p) = resolved
                && !ports.contains(&p)
            {
                ports.push(p);
            }
        }
    }
    sources.sort_by(|a, b| a.0.cmp(&b.0));
    (sources, ports)
}

fn add_source(sources: &mut Vec<SourceOf>, (name, source): (String, Source), node: &NodeId) {
    match sources.iter_mut().find(|(n, _, _)| *n == name) {
        Some((_, _, nodes)) => nodes.push(node.clone()),
        None => sources.push((name, source, vec![node.clone()])),
    }
}

/// The number of a named container port, found on a Pod the Service selects.
fn named_port(inputs: &Inputs, ns: &str, service: &Value, name: &str) -> Option<u32> {
    let selector = labels_at(service, "/spec/selector");
    if selector.is_empty() {
        return None;
    }
    inputs
        .pods
        .iter()
        .filter(|p| text(p, "/metadata/namespace") == ns)
        .filter(|p| {
            let labels = labels_at(p, "/metadata/labels");
            selector.iter().all(|(k, v)| labels.get(k) == Some(v))
        })
        .flat_map(|p| {
            p.pointer("/spec/containers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .flat_map(|c| {
                    c.get("ports")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                })
                .filter(|port| text(port, "/name") == name)
                .filter_map(|port| port.get("containerPort").and_then(Value::as_u64))
                .map(|n| n as u32)
                .collect::<Vec<_>>()
        })
        .next()
}

/// Who sends traffic for an Ingress or Gateway: the Pods of its controller.
fn source_of(node: &Node, ctx: &Context) -> (String, Source) {
    let controller = node.controller.as_deref().unwrap_or("").to_lowercase();
    let label = |labels: &Labels, key: &str, value: &str| {
        labels.get(key).map(String::as_str) == Some(value)
    };
    let (ns, name) = (
        node.namespace.clone().unwrap_or_default(),
        node.name.clone(),
    );
    let pick = |wanted: &dyn Fn(&str, &Labels) -> bool| -> Vec<Peer> {
        ctx.inputs
            .pods
            .iter()
            .filter_map(|p| {
                let namespace = text(p, "/metadata/namespace");
                let labels = labels_at(p, "/metadata/labels");
                wanted(namespace, &labels).then(|| Peer {
                    namespace: namespace.to_string(),
                    labels,
                })
            })
            .collect()
    };
    let (title, peers): (String, Vec<Peer>) = if controller.contains("cilium") {
        return (format!("Cilium {}", node.name), Source::CiliumIngress);
    } else if controller.contains("ingress-nginx") {
        (
            "ingress-nginx".into(),
            pick(&|_, l| {
                label(l, "app.kubernetes.io/name", "ingress-nginx")
                    && label(l, "app.kubernetes.io/component", "controller")
            }),
        )
    } else if controller == crate::build::OPENSHIFT_ROUTER {
        // The router Pods of the IngressController (`default`, or a shard).
        (
            "OpenShift router".into(),
            pick(&|_, l| {
                l.contains_key(
                    "ingresscontroller.operator.openshift.io/deployment-ingresscontroller",
                )
            }),
        )
    } else if controller.contains("traefik") {
        (
            "Traefik".into(),
            pick(&|_, l| label(l, "app.kubernetes.io/name", "traefik")),
        )
    } else if controller.contains("envoyproxy") {
        (
            format!("Envoy proxy of {ns}/{name}"),
            pick(&|_, l| {
                label(l, "gateway.envoyproxy.io/owning-gateway-name", &name)
                    && label(l, "gateway.envoyproxy.io/owning-gateway-namespace", &ns)
            }),
        )
    } else if node.kind == Kind::Gateway {
        // Implementations that deploy a proxy per Gateway label it with the Gateway's name.
        (
            format!("proxy of {ns}/{name}"),
            pick(&|pod_ns, l| {
                pod_ns == ns && label(l, "gateway.networking.k8s.io/gateway-name", &name)
            }),
        )
    } else if controller.contains("haproxy") {
        (
            "HAProxy".into(),
            pick(&|_, l| label(l, "app.kubernetes.io/name", "kubernetes-ingress")),
        )
    } else if controller.contains("nginx") {
        (
            "NGINX".into(),
            pick(&|_, l| label(l, "app.kubernetes.io/name", "nginx-ingress")),
        )
    } else {
        (node.name.clone(), Vec::new())
    };
    if peers.is_empty() {
        (title, Source::Unknown)
    } else {
        (title, Source::Pods(peers))
    }
}

/// Which policies select `pod`, and what they say about `source` reaching `ports`.
fn judge(
    ctx: &Context,
    pod: &Value,
    namespace: &str,
    source: &Source,
    ports: &[Port],
) -> Judgement {
    let labels = labels_at(pod, "/metadata/labels");
    let mut j = Judgement::default();
    for policy in &ctx.policies {
        match policy.kind {
            PolicyKind::Kubernetes => {
                if policy.namespace.as_deref() != Some(namespace) {
                    continue;
                }
                kubernetes_policy(ctx, policy, &labels, source, ports, &mut j);
            }
            PolicyKind::Cilium => {
                cilium_policy(ctx, policy, &labels, namespace, source, ports, &mut j)
            }
        }
    }
    j
}

fn kubernetes_policy(
    ctx: &Context,
    policy: &PolicyRef,
    labels: &Labels,
    source: &Source,
    ports: &[Port],
    j: &mut Judgement,
) {
    let spec = &policy.object["spec"];
    let selector = spec.get("podSelector").cloned().unwrap_or(Value::Null);
    if !selector_matches(&selector, labels) {
        return;
    }
    // `policyTypes` defaults to Ingress (and Egress when there are egress rules).
    let ingress = spec
        .get("policyTypes")
        .and_then(Value::as_array)
        .is_none_or(|t| t.iter().any(|t| t.as_str() == Some("Ingress")));
    if !ingress {
        return;
    }
    j.selecting.insert(policy.id.clone());
    let policy_ns = policy.namespace.clone().unwrap_or_default();
    for rule in spec
        .get("ingress")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (from_ok, from_unsure) = match rule.get("from").and_then(Value::as_array) {
            None => (true, false),
            Some(peers) if peers.is_empty() => (true, false),
            Some(peers) => {
                let mut matched = false;
                let mut unsure = false;
                for peer in peers {
                    match peer_matches(ctx, peer, &policy_ns, source) {
                        Some(true) => matched = true,
                        Some(false) => {}
                        None => unsure = true,
                    }
                }
                (matched, unsure)
            }
        };
        let (ports_ok, ports_unsure) = rule_ports(rule.get("ports"), ports);
        if from_ok && ports_ok {
            j.allowed_by.insert(policy.id.clone());
        } else if from_unsure && !from_ok && (ports_ok || ports_unsure) {
            j.unsure
                .push("rules by IP range, or the controller's Pods weren't found");
        } else if from_ok && ports_unsure {
            j.unsure.push("ports that can't be resolved");
        }
    }
}

/// Whether a `from` peer covers the source: `None` when it can't be told.
fn peer_matches(ctx: &Context, peer: &Value, policy_ns: &str, source: &Source) -> Option<bool> {
    if peer.get("ipBlock").is_some() {
        return None;
    }
    let pods = match source {
        Source::Pods(pods) => pods,
        // The controller's Pods weren't found.
        Source::Unknown => return None,
        // Cilium's proxy isn't a Pod a selector can name.
        Source::CiliumIngress => return None,
    };
    let namespace_selector = peer.get("namespaceSelector");
    let pod_selector = peer.get("podSelector");
    let mut matched = false;
    // A Namespace that isn't visible has labels nobody knows: a selector on anything but the
    // name label can't be judged for it (`NotIn` would accept the missing key).
    let mut unknown = false;
    for p in pods {
        let namespace_ok = match namespace_selector {
            Some(sel) => match ctx.namespaces.get(&p.namespace) {
                Some(labels) => Some(selector_matches(sel, labels)),
                None => {
                    let name_only =
                        Labels::from([(NAMESPACE_NAME.to_string(), p.namespace.clone())]);
                    if !selector_matches(&name_part(sel), &name_only) {
                        Some(false)
                    } else if selects_only_the_name(sel) {
                        Some(true)
                    } else {
                        None
                    }
                }
            },
            // Only a podSelector: the policy's own namespace.
            None => Some(p.namespace == policy_ns),
        };
        if namespace_ok == Some(false)
            || !pod_selector.is_none_or(|sel| selector_matches(sel, &p.labels))
        {
            continue;
        }
        match namespace_ok {
            Some(_) => matched = true,
            None => unknown = true,
        }
    }
    if matched {
        Some(true)
    } else if unknown {
        None
    } else {
        Some(false)
    }
}

const NAMESPACE_NAME: &str = "kubernetes.io/metadata.name";

/// The part of a selector that looks at the name label every Namespace has.
fn name_part(selector: &Value) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(m) = selector.get("matchLabels").and_then(Value::as_object) {
        let kept: serde_json::Map<String, Value> = m
            .iter()
            .filter(|(k, _)| k.as_str() == NAMESPACE_NAME)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        out.insert("matchLabels".into(), Value::Object(kept));
    }
    if let Some(l) = selector.get("matchExpressions").and_then(Value::as_array) {
        let kept: Vec<Value> = l
            .iter()
            .filter(|e| e.get("key").and_then(Value::as_str) == Some(NAMESPACE_NAME))
            .cloned()
            .collect();
        out.insert("matchExpressions".into(), Value::Array(kept));
    }
    Value::Object(out)
}

/// Whether a selector only looks at the name label every Namespace has.
fn selects_only_the_name(selector: &Value) -> bool {
    const NAME: &str = "kubernetes.io/metadata.name";
    let labels_ok = selector
        .get("matchLabels")
        .and_then(Value::as_object)
        .is_none_or(|m| m.keys().all(|k| k == NAME));
    let expressions_ok = selector
        .get("matchExpressions")
        .and_then(Value::as_array)
        .is_none_or(|l| {
            l.iter()
                .all(|e| e.get("key").and_then(Value::as_str) == Some(NAME))
        });
    labels_ok && expressions_ok
}

/// Whether a rule's `ports` let the Service's target ports through: `(allowed, unsure)`.
fn rule_ports(rule_ports: Option<&Value>, ports: &[Port]) -> (bool, bool) {
    let Some(list) = rule_ports
        .and_then(Value::as_array)
        .filter(|l| !l.is_empty())
    else {
        return (true, false);
    };
    if ports.is_empty() {
        return (false, true);
    }
    let mut unsure = false;
    for wanted in ports {
        for entry in list {
            let protocol = entry
                .get("protocol")
                .and_then(Value::as_str)
                .unwrap_or("TCP");
            if protocol != "TCP" {
                continue;
            }
            match (entry.get("port"), wanted) {
                (None, _) => return (true, false),
                (Some(Value::Number(n)), Port::Number(w)) => {
                    let start = n.as_u64().unwrap_or(0) as u32;
                    let end = entry
                        .get("endPort")
                        .and_then(Value::as_u64)
                        .map(|e| e as u32)
                        .unwrap_or(start);
                    if (start..=end).contains(w) {
                        return (true, false);
                    }
                }
                (Some(Value::String(name)), Port::Named(w)) if name == w => return (true, false),
                (Some(Value::String(_)), Port::Number(_))
                | (Some(Value::Number(_)), Port::Named(_)) => unsure = true,
                _ => {}
            }
        }
    }
    (false, unsure)
}

fn cilium_policy(
    ctx: &Context,
    policy: &PolicyRef,
    labels: &Labels,
    namespace: &str,
    source: &Source,
    ports: &[Port],
    j: &mut Judgement,
) {
    // A namespaced policy only selects Pods of its namespace.
    if policy
        .namespace
        .as_deref()
        .is_some_and(|ns| ns != namespace)
    {
        return;
    }
    let mut specs: Vec<&Value> = Vec::new();
    if let Some(spec) = policy.object.get("spec") {
        specs.push(spec);
    }
    specs.extend(
        policy
            .object
            .get("specs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten(),
    );
    // What Cilium matches an endpoint selector against: its labels, its namespace and the
    // namespace's labels.
    let pod_labels = |labels: &Labels, ns: &str| -> Labels {
        let mut all = labels.clone();
        all.insert("io.kubernetes.pod.namespace".into(), ns.to_string());
        for (k, v) in ctx.namespaces.get(ns).into_iter().flatten() {
            all.insert(format!("io.cilium.k8s.namespace.labels.{k}"), v.clone());
        }
        all
    };
    let me = pod_labels(labels, namespace);
    for spec in specs {
        let selector = spec
            .get("endpointSelector")
            .or_else(|| spec.get("nodeSelector"))
            .cloned()
            .unwrap_or(Value::Null);
        if spec.get("nodeSelector").is_some() || !selector_matches(&selector, &me) {
            continue;
        }
        let policy_ns = policy.namespace.as_deref();
        let allow = spec.get("ingress").and_then(Value::as_array);
        let deny = spec.get("ingressDeny").and_then(Value::as_array);
        if allow.is_none() && deny.is_none() {
            continue;
        }
        // Any allow rule makes the selected Pods default-deny for ingress, unless the policy
        // turns that off (`enableDefaultDeny.ingress: false`).
        let isolates = spec
            .pointer("/enableDefaultDeny/ingress")
            .and_then(Value::as_bool)
            != Some(false);
        if allow.is_some() && isolates {
            j.selecting.insert(policy.id.clone());
        }
        for rule in allow.into_iter().flatten() {
            let (from_ok, from_unsure) = cilium_rule(ctx, rule, policy_ns, source, &pod_labels);
            let (ports_ok, ports_unsure, l7) = cilium_ports(rule.get("toPorts"), ports);
            if from_ok && ports_ok {
                if l7 {
                    // Only some requests (a method, a path) are let through. The L7 proxy
                    // enforces this also when default deny is off, so the policy counts.
                    j.selecting.insert(policy.id.clone());
                    j.unsure.push("L7 rules");
                } else {
                    j.allowed_by.insert(policy.id.clone());
                }
            } else if from_unsure || ports_unsure {
                j.unsure.push("CIDR, entity or L7 rules");
            }
        }
        for rule in deny.into_iter().flatten() {
            let (from_ok, from_unsure) = cilium_rule(ctx, rule, policy_ns, source, &pod_labels);
            let (ports_ok, ports_unsure, _) = cilium_ports(rule.get("toPorts"), ports);
            if from_ok && ports_ok {
                j.selecting.insert(policy.id.clone());
                j.denied_by.insert(policy.id.clone());
            } else if (from_ok || from_unsure) && (ports_ok || ports_unsure) {
                // A deny that might match still shows, as unsure: not as a definite one.
                j.selecting.insert(policy.id.clone());
                j.deny_unsure = true;
                j.unsure.push("CIDR, entity or L7 rules");
            }
        }
    }
}

/// Whether a Cilium ingress rule covers the source: `(matches, unsure)`.
fn cilium_rule(
    ctx: &Context,
    rule: &Value,
    policy_ns: Option<&str>,
    source: &Source,
    pod_labels: &dyn Fn(&Labels, &str) -> Labels,
) -> (bool, bool) {
    let has = |key: &str| rule.get(key).is_some_and(|v| !v.is_null());
    let peers = [
        "fromEndpoints",
        "fromEntities",
        "fromCIDR",
        "fromCIDRSet",
        "fromRequires",
        "fromGroups",
    ];
    if !peers.iter().any(|k| has(k)) {
        // Only `toPorts`: from anywhere.
        return (true, false);
    }
    let mut matched = false;
    let mut unsure = ["fromCIDR", "fromCIDRSet", "fromRequires", "fromGroups"]
        .iter()
        .any(|k| has(k));
    for entity in rule
        .get("fromEntities")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        match (entity, source) {
            ("all", _) => matched = true,
            ("cluster", Source::Pods(_) | Source::CiliumIngress) => matched = true,
            ("ingress", Source::CiliumIngress) => matched = true,
            (_, Source::Unknown) => unsure = true,
            _ => {}
        }
    }
    for selector in rule
        .get("fromEndpoints")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match source {
            Source::Pods(pods) => {
                let selects_namespace = selector
                    .get("matchLabels")
                    .and_then(Value::as_object)
                    .is_some_and(|m| {
                        m.keys().any(|k| {
                            plain_key(k) == "io.kubernetes.pod.namespace"
                                || plain_key(k).starts_with("io.cilium.k8s.namespace.labels.")
                        })
                    });
                if pods.iter().any(|p| {
                    // A namespaced policy's selector without a namespace stays in its namespace.
                    let own = policy_ns.is_none_or(|ns| selects_namespace || ns == p.namespace);
                    own && selector_matches(selector, &pod_labels(&p.labels, &p.namespace))
                }) {
                    matched = true;
                }
            }
            // The Ingress proxy isn't an endpoint a selector names.
            Source::CiliumIngress => {}
            Source::Unknown => unsure = true,
        }
    }
    let _ = ctx;
    (matched, unsure && !matched)
}

/// Whether a Cilium rule's `toPorts` let the target ports through:
/// `(allowed, unsure, only some requests (L7 rules))`. The L7 flag belongs to the clause that
/// matched the port, not to any other clause of the rule.
fn cilium_ports(to_ports: Option<&Value>, ports: &[Port]) -> (bool, bool, bool) {
    let Some(list) = to_ports.and_then(Value::as_array).filter(|l| !l.is_empty()) else {
        return (true, false, false);
    };
    if ports.is_empty() {
        return (false, true, false);
    }
    let mut unsure = false;
    let mut l7_match = false;
    for wanted in ports {
        for entry in list {
            let l7 = entry.get("rules").is_some_and(|v| !v.is_null());
            let hit = match entry
                .get("ports")
                .and_then(Value::as_array)
                .filter(|d| !d.is_empty())
            {
                // No ports named: every port.
                None => true,
                Some(declared) => declared.iter().any(|port| {
                    let number = text(port, "/port");
                    let end = text(port, "/endPort");
                    match wanted {
                        Port::Number(w) => match number.parse::<u32>() {
                            Ok(start) => {
                                let end = end.parse::<u32>().unwrap_or(start);
                                (start..=end).contains(w)
                            }
                            // A named port.
                            Err(_) => {
                                unsure = true;
                                false
                            }
                        },
                        Port::Named(name) => {
                            if number == *name {
                                true
                            } else {
                                unsure = true;
                                false
                            }
                        }
                    }
                }),
            };
            if hit {
                if l7 {
                    l7_match = true;
                } else {
                    return (true, false, false);
                }
            }
        }
    }
    if l7_match {
        (true, false, true)
    } else {
        (false, unsure, false)
    }
}

/// The node of a policy.
fn policy_node(policy: &PolicyRef) -> Node {
    let object = policy.object;
    let (api_kind, name) = match (policy.kind, &policy.namespace) {
        (PolicyKind::Kubernetes, _) => ("NetworkPolicy", text(object, "/metadata/name")),
        (PolicyKind::Cilium, Some(_)) => ("CiliumNetworkPolicy", text(object, "/metadata/name")),
        (PolicyKind::Cilium, None) => (
            "CiliumClusterwideNetworkPolicy",
            text(object, "/metadata/name"),
        ),
    };
    let mut node = Node::new(
        policy.id.clone(),
        Kind::Policy,
        api_kind,
        policy.namespace.as_deref(),
        name,
    );
    let spec = &object["spec"];
    match policy.kind {
        PolicyKind::Kubernetes => {
            let rules = spec
                .get("ingress")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            node.info = if rules == 0 {
                "ingress: deny all".into()
            } else {
                format!(
                    "ingress: {rules} {}",
                    if rules == 1 { "rule" } else { "rules" }
                )
            };
            node.fact("Selects", describe(spec.get("podSelector")));
            node.fact(
                "Types",
                spec.get("policyTypes")
                    .and_then(Value::as_array)
                    .map(|t| {
                        t.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_else(|| "Ingress".into()),
            );
        }
        PolicyKind::Cilium => {
            // `spec` and every entry of `specs`, each with its own selector.
            let mut specs: Vec<&Value> = object.get("spec").into_iter().collect();
            specs.extend(
                object
                    .get("specs")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten(),
            );
            let count = |spec: &Value, key: &str| {
                spec.get(key)
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0)
            };
            let rules: usize = specs
                .iter()
                .map(|s| count(s, "ingress") + count(s, "ingressDeny"))
                .sum();
            node.info = format!(
                "ingress: {rules} {}",
                if rules == 1 { "rule" } else { "rules" }
            );
            let mut selects: Vec<String> = specs
                .iter()
                .map(|s| describe(s.get("endpointSelector")))
                .collect();
            selects.dedup();
            node.fact(
                "Selects",
                if selects.is_empty() {
                    describe(None)
                } else {
                    selects.join(" | ")
                },
            );
        }
    }
    node
}

/// `app=web, tier=frontend`, or `all Pods`.
fn describe(selector: Option<&Value>) -> String {
    let mut parts: Vec<String> = selector
        .and_then(|s| s.get("matchLabels"))
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, v)| format!("{}={}", plain_key(k), v.as_str().unwrap_or("")))
                .collect()
        })
        .unwrap_or_default();
    if let Some(n) = selector
        .and_then(|s| s.get("matchExpressions"))
        .and_then(Value::as_array)
    {
        parts.extend(n.iter().map(|e| {
            format!(
                "{} {}",
                text(e, "/key"),
                text(e, "/operator").to_lowercase()
            )
        }));
    }
    if parts.is_empty() {
        "all Pods".into()
    } else {
        parts.join(", ")
    }
}
