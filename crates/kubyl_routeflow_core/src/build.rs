//! Builds the graph from cached objects: Ingresses and Gateway API routes down to the Pods, and
//! the certificates that terminate TLS on the way.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use kubyl_base::types::Tone;
use kubyl_resources_core::format::{array_at, int_at, str_at};
use kubyl_resources_core::gateway::{self, Gateway, ParentRef, Route};
use serde_json::Value;

use crate::certs;
use crate::inputs::{CertLookup, Inputs, Options, Start};
use crate::model::{
    CertSummary, Edge, EdgeKind, Graph, Health, Kind, Node, NodeId, PathKind, PathRule, PodInfo,
    Weight,
};

/// `spec.controller` of an OpenShift Route: what the OpenShift router serves.
pub const OPENSHIFT_ROUTER: &str = "openshift.io/ingress-to-route";

type Key = (String, String);

fn key(namespace: &str, name: &str) -> Key {
    (namespace.to_string(), name.to_string())
}

fn name_of(v: &Value) -> &str {
    str_at(v, "/metadata/name")
}

fn ns_of(v: &Value) -> &str {
    str_at(v, "/metadata/namespace")
}

/// Builds the graph around `start`.
pub fn build(inputs: &Inputs, start: &Start, options: &Options) -> Graph {
    let mut b = Builder::new(inputs, options);
    // A Service or workload start shows it even when no route points at it.
    let seed_services = matches!(
        start,
        Start::Object { kind, .. }
            if matches!(
                kind.as_str(),
                "Service" | "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet" | "Pod"
            )
    );
    for ingress in &inputs.ingresses {
        b.ingress(ingress);
    }
    for gateway in &inputs.gateways {
        b.gateway(gateway);
    }
    for (kind, route) in &inputs.routes {
        b.route(kind, route);
    }
    for route in &inputs.openshift_routes {
        b.openshift_route(route);
    }
    if seed_services {
        for service in &inputs.services {
            b.service(ns_of(service), name_of(service));
        }
    }
    b.secrets();
    let graph = b.graph;
    let mut graph = restrict(graph, start);
    // After the restriction: only the Pod groups that stay need their policies judged.
    crate::policy::apply(&mut graph, inputs);
    graph
}

struct Builder<'a> {
    inputs: &'a Inputs,
    options: &'a Options,
    graph: Graph,
    services: HashMap<Key, &'a Value>,
    secrets: HashMap<Key, &'a Value>,
    gateways: HashMap<Key, &'a Value>,
    classes: HashMap<String, &'a Value>,
    gateway_classes: HashMap<String, &'a Value>,
    replica_sets: HashMap<Key, &'a Value>,
    /// Hosts each Secret has to cover.
    tls_hosts: BTreeMap<NodeId, BTreeSet<String>>,
}

impl<'a> Builder<'a> {
    fn new(inputs: &'a Inputs, options: &'a Options) -> Self {
        let map = |items: &'a [std::sync::Arc<Value>]| -> HashMap<Key, &'a Value> {
            items
                .iter()
                .map(|v| (key(ns_of(v), name_of(v)), v.as_ref()))
                .collect()
        };
        let by_name = |items: &'a [std::sync::Arc<Value>]| -> HashMap<String, &'a Value> {
            items
                .iter()
                .map(|v| (name_of(v).to_string(), v.as_ref()))
                .collect()
        };
        Self {
            inputs,
            options,
            graph: Graph::default(),
            services: map(&inputs.services),
            secrets: map(&inputs.secrets),
            gateways: map(&inputs.gateways),
            classes: by_name(&inputs.ingress_classes),
            gateway_classes: by_name(&inputs.gateway_classes),
            replica_sets: map(&inputs.replica_sets),
            tls_hosts: BTreeMap::new(),
        }
    }

    fn add(&mut self, node: Node) -> NodeId {
        let id = node.id.clone();
        self.graph.nodes.entry(id.clone()).or_insert(node);
        id
    }

    // ---- Ingress ------------------------------------------------------------------------

    fn ingress(&mut self, ing: &Value) {
        let ns = ns_of(ing).to_string();
        let name = name_of(ing).to_string();
        let id = format!("ing/{ns}/{name}");
        let mut node = Node::new(&id, Kind::Ingress, "Ingress", Some(&ns), &name);

        let class_name = match str_at(ing, "/spec/ingressClassName") {
            "" => str_at(ing, "/metadata/annotations/kubernetes.io~1ingress.class"),
            c => c,
        };
        let class = if class_name.is_empty() {
            // The default class takes an Ingress without one.
            self.classes.values().copied().find(|c| {
                str_at(
                    c,
                    "/metadata/annotations/ingressclass.kubernetes.io~1is-default-class",
                ) == "true"
            })
        } else {
            self.classes.get(class_name).copied()
        };
        match class {
            Some(class) => {
                node.controller = Some(str_at(class, "/spec/controller").to_string());
                node.info = format!("class {}", name_of(class));
                node.fact("Class", name_of(class));
                node.fact("Controller", str_at(class, "/spec/controller"));
            }
            None if !class_name.is_empty() => {
                node.info = format!("class {class_name}");
                node.issue(
                    Health::Warn,
                    format!(
                        "IngressClass {class_name} doesn't exist: no controller serves this Ingress"
                    ),
                );
            }
            None => {
                node.info = "no class".into();
                node.issue(
                    Health::Warn,
                    "No ingress class and no default class: a controller may not pick this Ingress up",
                );
            }
        }
        let addresses: Vec<String> = array_at(ing, "/status/loadBalancer/ingress")
            .iter()
            .filter_map(|a| {
                let ip = str_at(a, "/ip");
                let host = str_at(a, "/hostname");
                [ip, host]
                    .into_iter()
                    .find(|s| !s.is_empty())
                    .map(String::from)
            })
            .collect();
        // Many clusters (NodePort, hostNetwork, kind) never publish an address: not a problem.
        node.fact("Address", addresses.join(", "));
        self.add(node);

        let mut hosts: BTreeSet<String> = BTreeSet::new();
        for rule in array_at(ing, "/spec/rules") {
            let host = str_at(rule, "/host");
            hosts.insert(host.to_string());
            let entry = self.entry(if host.is_empty() { "any host" } else { host });
            self.graph.connect(Edge::new(&entry, &id, EdgeKind::Routes));
            for path in array_at(rule, "/http/paths") {
                let p = match str_at(path, "/path") {
                    "" => "/",
                    p => p,
                };
                let path_type = str_at(path, "/pathType");
                let label = if path_type == "Exact" {
                    format!("= {p}")
                } else {
                    p.to_string()
                };
                let rule = PathRule::new(
                    if path_type == "Exact" {
                        PathKind::Exact
                    } else if path_type == "ImplementationSpecific"
                        && p.contains(['[', ']', '(', ')', '*', '+', '?', '\\', '^', '$', '|', '{'])
                    {
                        // The controller may read it as a regular expression: the trace can
                        // only offer it as an alternative.
                        PathKind::Regex
                    } else {
                        PathKind::Prefix
                    },
                    p,
                );
                self.ingress_backend(&id, &ns, path.get("backend"), label, host, rule);
            }
        }
        if let Some(default) = ing.pointer("/spec/defaultBackend") {
            self.ingress_backend(
                &id,
                &ns,
                Some(default),
                "default backend".into(),
                "",
                PathRule::new(PathKind::Any, ""),
            );
        }
        for tls in array_at(ing, "/spec/tls") {
            let secret = str_at(tls, "/secretName");
            let tls_hosts: Vec<String> = array_at(tls, "/hosts")
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            let wanted: Vec<String> = if tls_hosts.is_empty() {
                hosts.iter().filter(|h| !h.is_empty()).cloned().collect()
            } else {
                tls_hosts.clone()
            };
            if secret.is_empty() {
                // TLS with the controller's default certificate.
                if let Some(n) = self.graph.node_mut(&id) {
                    n.fact(
                        "TLS",
                        format!("default certificate for {}", wanted.join(", ")),
                    );
                }
                continue;
            }
            let secret_id = self.secret_node(&ns, secret);
            self.tls_hosts
                .entry(secret_id.clone())
                .or_default()
                .extend(wanted.iter().cloned());
            self.graph.connect(
                Edge::new(&id, &secret_id, EdgeKind::TerminatesTls).label(wanted.join(", ")),
            );
        }
    }

    fn ingress_backend(
        &mut self,
        from: &str,
        ns: &str,
        backend: Option<&Value>,
        label: String,
        host: &str,
        rule: PathRule,
    ) {
        let Some(backend) = backend else { return };
        if let Some(service) = backend.get("service") {
            let name = str_at(service, "/name");
            let port_number = int_at(service, "/port/number");
            let port_name = str_at(service, "/port/name");
            let target = self.service(ns, name);
            let port = if port_number > 0 {
                Some(PortRef::Number(port_number))
            } else if !port_name.is_empty() {
                Some(PortRef::Name(port_name.to_string()))
            } else {
                None
            };
            let mut edge = Edge::new(from, &target, EdgeKind::Routes)
                .label(label)
                .paths(vec![rule])
                .hosts(vec![host.to_string()]);
            if let (Some(port), Some(svc)) = (&port, self.services.get(&key(ns, name)))
                && !has_port(svc, port)
            {
                edge = edge.broken(format!("Service {name} has no port {}", port.text()));
            }
            self.graph.connect(edge);
        } else if let Some(resource) = backend.get("resource") {
            let kind = str_at(resource, "/kind");
            let name = str_at(resource, "/name");
            let id = format!("backend/{ns}/{kind}/{name}");
            let mut node = Node::new(&id, Kind::Backend, kind, Some(ns), name);
            node.info = kind.to_string();
            self.add(node);
            self.graph.connect(
                Edge::new(from, &id, EdgeKind::Routes)
                    .label(label)
                    .paths(vec![rule])
                    .hosts(vec![host.to_string()]),
            );
        }
    }

    fn entry(&mut self, host: &str) -> NodeId {
        let id = format!("entry/{host}");
        let mut node = Node::new(&id, Kind::Entry, "", None, host);
        node.info = "client".into();
        self.add(node)
    }

    // ---- Gateway API --------------------------------------------------------------------

    fn gateway(&mut self, gw: &Value) {
        let ns = ns_of(gw).to_string();
        let name = name_of(gw).to_string();
        let id = format!("gw/{ns}/{name}");
        let parsed = Gateway::parse(gw);
        let mut node = Node::new(&id, Kind::Gateway, "Gateway", Some(&ns), &name);
        node.fact("Class", &parsed.class);
        match self.gateway_classes.get(parsed.class.as_str()) {
            Some(class) => {
                let (controller, (state, tone)) = gateway::gateway_class(class);
                node.fact("Controller", &controller);
                node.controller = Some(controller);
                if tone == Tone::Bad {
                    node.issue(
                        Health::Broken,
                        format!("GatewayClass {}: {state}", parsed.class),
                    );
                }
            }
            None => node.issue(
                Health::Warn,
                format!("GatewayClass {} doesn't exist", parsed.class),
            ),
        }
        let (state, tone) = parsed.state();
        node.info = state.clone();
        match tone {
            Tone::Bad => node.issue(Health::Broken, gateway_message(&parsed.conditions, &state)),
            Tone::Warning => node.issue(Health::Warn, "Not programmed yet"),
            _ => {}
        }
        node.fact("Addresses", parsed.addresses.join(", "));
        self.add(node);

        for address in &parsed.addresses {
            let entry = self.entry(address);
            self.graph.connect(Edge::new(&entry, &id, EdgeKind::Routes));
        }
        let raw_listeners = array_at(gw, "/spec/listeners");
        for listener in &parsed.listeners {
            let lid = format!("lis/{ns}/{name}/{}", listener.name);
            let mut ln = Node::new(&lid, Kind::Listener, "Listener", Some(&ns), &listener.name);
            ln.info = format!(
                "{} :{}{}",
                listener.protocol,
                listener.port,
                if listener.hostname.is_empty() {
                    String::new()
                } else {
                    format!(" {}", listener.hostname)
                }
            );
            ln.fact("Protocol", &listener.protocol);
            ln.fact("Port", listener.port.to_string());
            ln.fact("Hostname", &listener.hostname);
            ln.fact("Routes from", &listener.allowed_namespaces);
            if let Some(n) = listener.attached_routes {
                ln.fact("Attached routes", n.to_string());
            }
            let (state, tone) = listener.state();
            match tone {
                Tone::Bad => ln.issue(
                    Health::Broken,
                    gateway_message(&listener.conditions, &state),
                ),
                Tone::Warning => ln.issue(Health::Warn, "Not programmed yet"),
                _ => {}
            }
            self.add(ln);
            self.graph.connect(Edge::new(&id, &lid, EdgeKind::Contains));

            // TLS: the Secrets that terminate it (none for passthrough).
            let raw = raw_listeners
                .iter()
                .find(|l| str_at(l, "/name") == listener.name);
            let Some(tls) = raw.and_then(|l| l.get("tls")) else {
                continue;
            };
            if str_at(tls, "/mode") == "Passthrough" {
                if let Some(n) = self.graph.node_mut(&lid) {
                    n.fact("TLS", "passthrough: the backend terminates it");
                }
                continue;
            }
            for cert in array_at(tls, "/certificateRefs") {
                let kind = match str_at(cert, "/kind") {
                    "" => "Secret",
                    k => k,
                };
                if kind != "Secret" {
                    continue;
                }
                let secret_ns = match str_at(cert, "/namespace") {
                    "" => ns.as_str(),
                    other => other,
                };
                let secret_name = str_at(cert, "/name");
                let secret_id = self.secret_node(secret_ns, secret_name);
                if !listener.hostname.is_empty() {
                    self.tls_hosts
                        .entry(secret_id.clone())
                        .or_default()
                        .insert(listener.hostname.clone());
                }
                let mut edge = Edge::new(&lid, &secret_id, EdgeKind::TerminatesTls).label(
                    if listener.hostname.is_empty() {
                        "*".to_string()
                    } else {
                        listener.hostname.clone()
                    },
                );
                if secret_ns != ns
                    && !self.granted(secret_ns, "Gateway", &ns, "", "Secret", secret_name)
                {
                    edge = edge.broken(format!(
                        "No ReferenceGrant in {secret_ns} lets Gateway {ns}/{name} use Secret {secret_name}"
                    ));
                }
                self.graph.connect(edge);
            }
        }
    }

    /// Whether a ReferenceGrant in `target_ns` lets `from_kind` objects of `from_ns` refer to
    /// the object (`to_group`, `to_kind`, `name`).
    fn granted(
        &self,
        target_ns: &str,
        from_kind: &str,
        from_ns: &str,
        to_group: &str,
        to_kind: &str,
        name: &str,
    ) -> bool {
        self.inputs
            .reference_grants
            .iter()
            .filter(|g| ns_of(g) == target_ns)
            .any(|g| {
                let from = array_at(g, "/spec/from").iter().any(|f| {
                    str_at(f, "/group") == gateway::GROUP
                        && str_at(f, "/kind") == from_kind
                        && str_at(f, "/namespace") == from_ns
                });
                let to = array_at(g, "/spec/to").iter().any(|t| {
                    str_at(t, "/group") == to_group
                        && str_at(t, "/kind") == to_kind
                        && match str_at(t, "/name") {
                            "" => true,
                            only => only == name,
                        }
                });
                from && to
            })
    }

    fn route(&mut self, kind: &str, value: &Value) {
        let mut route = Route::parse(value);
        route.kind = kind.to_string();
        let ns = route.namespace.clone();
        let name = name_of(value).to_string();
        let id = format!("route/{kind}/{ns}/{name}");
        let mut node = Node::new(&id, Kind::Route, kind, Some(&ns), &name);
        let (state, tone) = route.state();
        node.info = if route.hostnames.is_empty() {
            state.clone()
        } else {
            route.hostnames.join(", ")
        };
        node.fact("Status", &state);
        node.fact("Hostnames", route.hostnames.join(", "));
        match tone {
            Tone::Bad => {
                let message = route
                    .statuses
                    .iter()
                    .flat_map(|s| s.conditions.iter())
                    .find(|c| c.is_false() && !c.message.is_empty())
                    .map(|c| format!("{state}: {}", c.message))
                    .unwrap_or_else(|| state.clone());
                node.issue(Health::Broken, message);
            }
            Tone::Warning => node.issue(Health::Warn, state.clone()),
            _ => {}
        }
        let weight_total_zero = route
            .rules
            .iter()
            .any(|r| !r.backends.is_empty() && r.backends.iter().all(|b| b.weight == 0));
        if weight_total_zero {
            node.issue(
                Health::Warn,
                "A rule has only backends with weight 0: it gets no traffic",
            );
        }
        if route.parents.is_empty() {
            node.issue(
                Health::Warn,
                "No parents: the route isn't attached to anything",
            );
        }
        self.add(node);

        for parent in &route.parents {
            self.attach(&route, &id, parent);
        }
        for rule in &route.rules {
            let sum: i64 = rule.backends.iter().map(|b| b.weight.max(0)).sum();
            let mut label = rule.matches.join(" | ");
            if label == "everything" {
                label.clear();
            }
            if !rule.filters.is_empty() {
                let filters = rule.filters.join(", ");
                label = if label.is_empty() {
                    format!("[{filters}]")
                } else {
                    format!("{label} [{filters}]")
                };
            }
            let paths: Vec<PathRule> = rule
                .paths
                .iter()
                .map(|p| {
                    let kind = match p.kind.as_str() {
                        "" => PathKind::Any,
                        "Exact" => PathKind::Exact,
                        "PathPrefix" => PathKind::Prefix,
                        "Method" => PathKind::Method,
                        _ => PathKind::Regex,
                    };
                    PathRule {
                        kind,
                        value: p.value.clone(),
                        condition: p.condition.clone(),
                    }
                })
                .collect();
            for backend in &rule.backends {
                let weight = Weight {
                    weight: backend.weight,
                    share: if sum > 0 {
                        ((backend.weight.max(0) * 100 + sum / 2) / sum) as u8
                    } else {
                        0
                    },
                };
                if backend.is_service() {
                    let target = self.service(&backend.namespace, &backend.name);
                    let mut edge = Edge::new(&id, &target, EdgeKind::Routes)
                        .label(label.clone())
                        .paths(paths.clone());
                    edge.weight =
                        (rule.backends.len() > 1 || backend.weight != 1).then_some(weight);
                    if backend.namespace != ns
                        && !self.granted(
                            &backend.namespace,
                            kind,
                            &ns,
                            "",
                            "Service",
                            &backend.name,
                        )
                    {
                        edge = edge.broken(format!(
                            "No ReferenceGrant in {} lets {kind} {ns}/{name} use Service {}",
                            backend.namespace, backend.name
                        ));
                    } else if let (Some(port), Some(svc)) = (
                        backend.port,
                        self.services.get(&key(&backend.namespace, &backend.name)),
                    ) && !has_port(svc, &PortRef::Number(port))
                    {
                        edge = edge.broken(format!("Service {} has no port {port}", backend.name));
                    }
                    self.graph.connect(edge);
                } else {
                    let bid = format!(
                        "backend/{}/{}/{}",
                        backend.namespace, backend.kind, backend.name
                    );
                    let mut bn = Node::new(
                        &bid,
                        Kind::Backend,
                        &backend.kind,
                        Some(&backend.namespace),
                        &backend.name,
                    );
                    bn.info = backend.kind.clone();
                    self.add(bn);
                    let mut edge = Edge::new(&id, &bid, EdgeKind::Routes)
                        .label(label.clone())
                        .paths(paths.clone());
                    edge.weight = Some(weight);
                    self.graph.connect(edge);
                }
            }
        }
    }

    /// Connects a route to what its parent ref names.
    fn attach(&mut self, route: &Route, route_id: &str, parent: &ParentRef) {
        let label = if route.hostnames.is_empty() {
            String::new()
        } else {
            route.hostnames.join(", ")
        };
        if !parent.is_gateway() {
            if let Some(n) = self.graph.node_mut(route_id) {
                n.fact("Parent", format!("{} {}", parent.kind, parent.name));
            }
            return;
        }
        let gw_id = format!("gw/{}/{}", parent.namespace, parent.name);
        let Some(gw_raw) = self
            .gateways
            .get(&key(&parent.namespace, &parent.name))
            .copied()
        else {
            let mut missing = Node::new(
                &gw_id,
                Kind::Gateway,
                "Gateway",
                Some(&parent.namespace),
                &parent.name,
            );
            missing.info = "not found".into();
            missing.issue(Health::Broken, "Gateway not found");
            self.add(missing);
            self.graph.connect(
                Edge::new(&gw_id, route_id, EdgeKind::Routes)
                    .label(label)
                    .broken("Gateway not found"),
            );
            return;
        };
        let parsed = Gateway::parse(gw_raw);
        let raw_listeners = array_at(gw_raw, "/spec/listeners");
        let status = route.status_of(parent);
        let refused = status.and_then(|s| {
            let accepted = gateway::condition(&s.conditions, "Accepted")?;
            accepted.is_false().then(|| {
                if accepted.message.is_empty() {
                    format!("Not accepted: {}", accepted.reason)
                } else {
                    format!("Not accepted: {}", accepted.message)
                }
            })
        });

        let mut targets: Vec<&str> = Vec::new();
        if !parent.section.is_empty() && !parsed.listeners.iter().any(|l| l.name == parent.section)
        {
            let msg = format!("Gateway {} has no listener {}", parent.name, parent.section);
            if let Some(n) = self.graph.node_mut(route_id) {
                n.issue(Health::Broken, msg.clone());
            }
            self.graph.connect(
                Edge::new(&gw_id, route_id, EdgeKind::Routes)
                    .label(label)
                    .broken(msg),
            );
            return;
        }
        for listener in &parsed.listeners {
            // `sectionName` and `port` both have to fit the same listener.
            if !parent.section.is_empty() && listener.name != parent.section {
                continue;
            }
            if let Some(port) = parent.port
                && listener.port != port
            {
                continue;
            }
            let raw = raw_listeners
                .iter()
                .find(|l| str_at(l, "/name") == listener.name);
            if listener_takes(
                listener,
                raw,
                route,
                &parent.namespace,
                crate::policy::namespace_labels(self.inputs, &route.namespace).as_ref(),
            ) {
                targets.push(listener.name.as_str());
            }
        }
        if targets.is_empty() {
            let msg = format!(
                "No listener of Gateway {} takes this {}",
                parent.name, route.kind
            );
            if let Some(n) = self.graph.node_mut(route_id) {
                n.issue(Health::Broken, msg.clone());
            }
            self.graph.connect(
                Edge::new(&gw_id, route_id, EdgeKind::Routes)
                    .label(label)
                    .broken(msg),
            );
            return;
        }
        for listener in targets {
            let lid = format!("lis/{}/{}/{}", parent.namespace, parent.name, listener);
            // The hosts the request may carry: the route's, or the Listener's when the route
            // names none.
            let listener_host = parsed
                .listeners
                .iter()
                .find(|l| l.name == listener)
                .map(|l| l.hostname.clone())
                .unwrap_or_default();
            let (hosts, rank_hosts): (Vec<String>, Vec<String>) = if route.hostnames.is_empty() {
                (vec![listener_host], Vec::new())
            } else {
                // Only the names both accept: `*.example.com` on a Listener for
                // `shop.example.com` is `shop.example.com`. The route's own name stays
                // behind it, because an exact route name beats a wildcard one.
                route
                    .hostnames
                    .iter()
                    .filter_map(|h| {
                        if listener_host.is_empty() {
                            Some((h.clone(), h.clone()))
                        } else {
                            hostname_intersection(&listener_host, h).map(|i| (i, h.clone()))
                        }
                    })
                    .unzip()
            };
            let mut edge = Edge::new(&lid, route_id, EdgeKind::Routes)
                .label(label.clone())
                .hosts(hosts)
                .rank_hosts(rank_hosts);
            if let Some(reason) = &refused {
                edge = edge.broken(reason.clone());
            }
            self.graph.connect(edge);
        }
    }

    // ---- OpenShift Route ----------------------------------------------------------------

    /// `route.openshift.io/v1` Route: a host and path on the router, to a Service (and
    /// alternate Services by weight), optionally terminating TLS.
    fn openshift_route(&mut self, route: &Value) {
        let ns = ns_of(route).to_string();
        let name = name_of(route).to_string();
        let id = format!("osroute/{ns}/{name}");
        let mut node = Node::new(&id, Kind::Route, "Route", Some(&ns), &name);
        node.controller = Some(OPENSHIFT_ROUTER.to_string());
        let ingresses = array_at(route, "/status/ingress");
        let host = match str_at(route, "/spec/host") {
            "" => ingresses.first().map(|i| str_at(i, "/host")).unwrap_or(""),
            h => h,
        }
        .to_string();
        let path = str_at(route, "/spec/path").to_string();
        node.info = format!("{host}{path}");
        node.fact("Host", host.clone());
        node.fact("Path", path.clone());
        node.fact("Wildcard policy", str_at(route, "/spec/wildcardPolicy"));
        match route.pointer("/spec/port/targetPort") {
            Some(Value::Number(n)) => node.fact("Target port", n.to_string()),
            Some(Value::String(s)) => node.fact("Target port", s.clone()),
            _ => {}
        }

        // The router(s) that took it: `status.ingress[].conditions[Admitted]`.
        let mut routers: Vec<String> = Vec::new();
        for ingress in ingresses {
            let router = str_at(ingress, "/routerName");
            if !router.is_empty() {
                routers.push(router.to_string());
            }
            for condition in array_at(ingress, "/conditions") {
                if str_at(condition, "/type") == "Admitted"
                    && str_at(condition, "/status") == "False"
                {
                    let why = match str_at(condition, "/message") {
                        "" => str_at(condition, "/reason"),
                        m => m,
                    };
                    node.issue(
                        Health::Broken,
                        format!(
                            "Router {} didn't admit this route: {why}",
                            if router.is_empty() { "?" } else { router }
                        ),
                    );
                }
            }
        }
        if ingresses.is_empty() {
            node.issue(
                Health::Warn,
                "No router has admitted this route yet (no status)",
            );
        } else {
            node.fact("Router", routers.join(", "));
        }

        // TLS: edge and reencrypt terminate at the router with the route's certificate (inline,
        // or a Secret); passthrough leaves it to the Pods.
        let termination = str_at(route, "/spec/tls/termination").to_string();
        let mut tls_edge: Option<(NodeId, String)> = None;
        if !termination.is_empty() {
            node.fact("TLS", termination.clone());
            node.fact(
                "Insecure traffic",
                str_at(route, "/spec/tls/insecureEdgeTerminationPolicy"),
            );
        }
        let wanted: Vec<String> = [host.clone()]
            .into_iter()
            .filter(|h| !h.is_empty())
            .collect();
        if matches!(termination.as_str(), "edge" | "reencrypt") {
            let external = str_at(route, "/spec/tls/externalCertificate/name");
            let inline = str_at(route, "/spec/tls/certificate");
            if !external.is_empty() {
                let secret_id = self.secret_node(&ns, external);
                self.tls_hosts
                    .entry(secret_id.clone())
                    .or_default()
                    .extend(wanted.iter().cloned());
                tls_edge = Some((secret_id, wanted.join(", ")));
            } else if !inline.is_empty() {
                // The key next to it is never looked at.
                let cert_id = format!("rcert/{ns}/{name}");
                let mut cert_node =
                    Node::new(&cert_id, Kind::Certificate, "Route", Some(&ns), &name);
                match certs::summarize_pem(inline) {
                    CertLookup::Found(cert) => {
                        cert_node.info = self.expiry_text(&cert);
                        for (health, message) in self.cert_issues(&cert, &wanted) {
                            cert_node.issue(health, message);
                        }
                        cert_node.fact("Subject", cert.subject.clone());
                        cert_node.fact("Issuer", cert.issuer.clone());
                        cert_node.fact("Names", cert.names.join(", "));
                        cert_node.fact("Valid until", cert.not_after_date());
                        cert_node.fact("Fingerprint", cert.fingerprint.clone());
                        cert_node.fact("Where", "in the Route (spec.tls.certificate)");
                        cert_node.cert = Some(cert);
                    }
                    CertLookup::Invalid(why) => {
                        cert_node.info = "invalid".into();
                        cert_node.issue(
                            Health::Broken,
                            format!("spec.tls.certificate isn't a certificate: {why}"),
                        );
                    }
                    _ => {}
                }
                self.add(cert_node);
                tls_edge = Some((cert_id, wanted.join(", ")));
            } else {
                node.fact("Certificate", "the router's default certificate");
            }
        }
        self.add(node);
        if let Some((target, label)) = tls_edge {
            self.graph
                .connect(Edge::new(&id, &target, EdgeKind::TerminatesTls).label(label));
        }

        let entry = self.entry(if host.is_empty() { "any host" } else { &host });
        self.graph.connect(
            Edge::new(&entry, &id, EdgeKind::Routes).label(if path.is_empty() {
                String::new()
            } else {
                path.clone()
            }),
        );

        // The backends: `to`, then `alternateBackends`, by weight (default 100).
        let mut backends: Vec<(String, i64)> = Vec::new();
        if let Some(to) = route.pointer("/spec/to") {
            let weight = to.get("weight").and_then(Value::as_i64).unwrap_or(100);
            backends.push((str_at(to, "/name").to_string(), weight));
        }
        for alt in array_at(route, "/spec/alternateBackends") {
            let weight = alt.get("weight").and_then(Value::as_i64).unwrap_or(100);
            backends.push((str_at(alt, "/name").to_string(), weight));
        }
        let sum: i64 = backends.iter().map(|(_, w)| (*w).max(0)).sum();
        let target_port = match route.pointer("/spec/port/targetPort") {
            Some(Value::Number(n)) => n.as_i64().map(PortRef::Number),
            Some(Value::String(s)) if !s.is_empty() => Some(PortRef::Name(s.clone())),
            _ => None,
        };
        // A weight of zero is shown even on a single backend: the router sends it nothing.
        let many = backends.len() > 1 || backends.iter().any(|(_, w)| *w == 0);
        for (service, weight) in backends {
            if service.is_empty() {
                continue;
            }
            let target = self.service(&ns, &service);
            let mut edge = Edge::new(&id, &target, EdgeKind::Routes)
                .hosts(vec![host.clone()])
                .paths(vec![if path.is_empty() {
                    PathRule::new(PathKind::Any, "")
                } else {
                    // A Route's path is a prefix.
                    PathRule::new(PathKind::Prefix, &path)
                }]);
            if many {
                edge.weight = Some(Weight {
                    weight,
                    share: if sum > 0 {
                        ((weight.max(0) * 100 + sum / 2) / sum) as u8
                    } else {
                        0
                    },
                });
            }
            // `targetPort` names a port of the Pods behind the Service.
            if let (Some(port), Some(svc)) = (&target_port, self.services.get(&key(&ns, &service)))
                && !targets_port(svc, port)
            {
                edge = edge.broken(format!(
                    "Service {service} has no port that targets {}",
                    port.text()
                ));
            }
            self.graph.connect(edge);
        }
    }

    // ---- Service and below --------------------------------------------------------------

    /// The Service node, with its workloads and Pods below it.
    fn service(&mut self, ns: &str, name: &str) -> NodeId {
        let id = format!("svc/{ns}/{name}");
        if self.graph.nodes.contains_key(&id) {
            return id;
        }
        let mut node = Node::new(&id, Kind::Service, "Service", Some(ns), name);
        let Some(svc) = self.services.get(&key(ns, name)).copied() else {
            node.info = "not found".into();
            node.issue(Health::Broken, format!("Service {ns}/{name} doesn't exist"));
            self.add(node);
            return id;
        };
        let kind = match str_at(svc, "/spec/type") {
            "" => "ClusterIP",
            t => t,
        };
        node.fact("Type", kind);
        node.fact("Cluster IP", str_at(svc, "/spec/clusterIP"));
        let ports: Vec<String> = array_at(svc, "/spec/ports")
            .iter()
            .map(|p| {
                let name = str_at(p, "/name");
                let number = int_at(p, "/port");
                let target = p
                    .pointer("/targetPort")
                    .map(|t| {
                        t.as_i64()
                            .map(|n| n.to_string())
                            .or_else(|| t.as_str().map(String::from))
                    })
                    .unwrap_or(None)
                    .unwrap_or_default();
                match (name.is_empty(), target.is_empty()) {
                    (true, true) => number.to_string(),
                    (true, false) => format!("{number}→{target}"),
                    (false, true) => format!("{name} {number}"),
                    (false, false) => format!("{name} {number}→{target}"),
                }
            })
            .collect();
        node.fact("Ports", ports.join(", "));
        node.info = format!("{kind} {}", ports.first().cloned().unwrap_or_default())
            .trim()
            .to_string();

        if kind == "ExternalName" {
            node.fact("External name", str_at(svc, "/spec/externalName"));
            node.info = format!("→ {}", str_at(svc, "/spec/externalName"));
            self.add(node);
            return id;
        }

        // How clients reach it from outside.
        let lb: Vec<String> = array_at(svc, "/status/loadBalancer/ingress")
            .iter()
            .filter_map(|a| {
                [str_at(a, "/ip"), str_at(a, "/hostname")]
                    .into_iter()
                    .find(|s| !s.is_empty())
                    .map(String::from)
            })
            .collect();
        node.fact("Load balancer", lb.join(", "));
        if kind == "LoadBalancer" && lb.is_empty() {
            node.issue(Health::Warn, "LoadBalancer has no address yet");
        }

        let selector = svc.pointer("/spec/selector").and_then(Value::as_object);
        let pods: Vec<&Value> = match selector {
            Some(sel) if !sel.is_empty() => self
                .inputs
                .pods
                .iter()
                .map(|p| p.as_ref())
                .filter(|p| ns_of(p) == ns)
                .filter(|p| {
                    sel.iter().all(|(k, v)| {
                        p.pointer("/metadata/labels")
                            .and_then(|l| l.get(k))
                            .and_then(Value::as_str)
                            == v.as_str()
                    })
                })
                .collect(),
            _ => Vec::new(),
        };

        // Ready endpoints: EndpointSlices when there are any, else the ready Pods.
        let slices: Vec<&Value> = self
            .inputs
            .endpoint_slices
            .iter()
            .map(|s| s.as_ref())
            .filter(|s| {
                ns_of(s) == ns && str_at(s, "/metadata/labels/kubernetes.io~1service-name") == name
            })
            .collect();
        let ready_pods = pods.iter().filter(|p| pod_ready(p)).count();
        let ready = if slices.is_empty() {
            ready_pods
        } else {
            slices
                .iter()
                .flat_map(|s| array_at(s, "/endpoints").iter())
                .filter(|e| e.pointer("/conditions/ready").and_then(Value::as_bool) != Some(false))
                .count()
        };
        let has_selector = selector.is_some_and(|s| !s.is_empty());
        if has_selector || !slices.is_empty() {
            node.fact("Ready endpoints", ready.to_string());
            if ready == 0 {
                if has_selector && pods.is_empty() {
                    node.issue(Health::Broken, "The selector matches no Pods");
                } else {
                    node.issue(
                        Health::Broken,
                        "No ready endpoints: traffic has nowhere to go",
                    );
                }
            }
        }
        self.add(node);

        self.pod_groups(&id, ns, &pods);
        if kind == "LoadBalancer" || !lb.is_empty() {
            for address in &lb {
                let entry = self.entry(address);
                self.graph
                    .connect(Edge::new(&entry, &id, EdgeKind::Routes).label("LoadBalancer"));
            }
        }
        id
    }

    /// Workloads, ReplicaSets and Pod groups under a Service.
    fn pod_groups(&mut self, service_id: &str, ns: &str, pods: &[&Value]) {
        // controller kind and name → the Pods it runs
        let mut groups: BTreeMap<(String, String), Vec<&Value>> = BTreeMap::new();
        for pod in pods {
            let owner = array_at(pod, "/metadata/ownerReferences")
                .iter()
                .find(|o| o.get("controller").and_then(Value::as_bool) == Some(true))
                .map(|o| {
                    (
                        str_at(o, "/kind").to_string(),
                        str_at(o, "/name").to_string(),
                    )
                })
                .unwrap_or_default();
            groups.entry(owner).or_default().push(pod);
        }
        for ((owner_kind, owner_name), members) in groups {
            let pods_id = format!(
                "pods/{ns}/{}",
                if owner_name.is_empty() {
                    "-"
                } else {
                    &owner_name
                }
            );
            let mut pods_node = Node::new(
                &pods_id,
                Kind::Pods,
                "Pod",
                Some(ns),
                if owner_name.is_empty() {
                    "Pods"
                } else {
                    &owner_name
                },
            );
            let ready = members.iter().filter(|p| pod_ready(p)).count();
            pods_node.info = format!("{ready}/{} ready", members.len());
            for pod in &members {
                let (state, health) = pod_state(pod);
                pods_node.pods.push(PodInfo {
                    name: name_of(pod).to_string(),
                    ready: pod_ready(pod),
                    state,
                    health,
                });
            }
            pods_node.pods.sort_by(|a, b| a.name.cmp(&b.name));
            if ready == 0 {
                let worst = pods_node
                    .pods
                    .iter()
                    .map(|p| p.state.clone())
                    .find(|s| !matches!(s.as_str(), "Running" | "Completed"))
                    .unwrap_or_else(|| "not ready".into());
                pods_node.issue(Health::Broken, format!("No Pod is ready ({worst})"));
            } else if ready < members.len() {
                pods_node.issue(
                    Health::Warn,
                    format!(
                        "{} of {} Pods aren't ready",
                        members.len() - ready,
                        members.len()
                    ),
                );
            }
            self.add(pods_node);

            match owner_kind.as_str() {
                "" => {
                    self.graph
                        .connect(Edge::new(service_id, &pods_id, EdgeKind::Selects));
                }
                "ReplicaSet" => {
                    let rs_id = format!("rs/{ns}/{owner_name}");
                    let rs = self.replica_sets.get(&key(ns, &owner_name)).copied();
                    let mut rs_node = Node::new(
                        &rs_id,
                        Kind::ReplicaSet,
                        "ReplicaSet",
                        Some(ns),
                        &owner_name,
                    );
                    if let Some(rs) = rs {
                        rs_node.info = format!(
                            "{}/{} ready",
                            int_at(rs, "/status/readyReplicas"),
                            int_at(rs, "/spec/replicas")
                        );
                    }
                    self.add(rs_node);
                    self.graph
                        .connect(Edge::new(&rs_id, &pods_id, EdgeKind::Contains));
                    let owner = rs.and_then(|rs| {
                        array_at(rs, "/metadata/ownerReferences")
                            .iter()
                            .find(|o| str_at(o, "/kind") == "Deployment")
                    });
                    match owner {
                        Some(owner) => {
                            let wl = self.workload(ns, "Deployment", str_at(owner, "/name"));
                            self.graph
                                .connect(Edge::new(service_id, &wl, EdgeKind::Selects));
                            self.graph
                                .connect(Edge::new(&wl, &rs_id, EdgeKind::Contains));
                        }
                        None => {
                            self.graph
                                .connect(Edge::new(service_id, &rs_id, EdgeKind::Selects));
                        }
                    }
                }
                other => {
                    let wl = self.workload(ns, other, &owner_name);
                    self.graph
                        .connect(Edge::new(service_id, &wl, EdgeKind::Selects));
                    self.graph
                        .connect(Edge::new(&wl, &pods_id, EdgeKind::Contains));
                }
            }
        }
    }

    fn workload(&mut self, ns: &str, kind: &str, name: &str) -> NodeId {
        let id = format!("wl/{ns}/{kind}/{name}");
        if self.graph.nodes.contains_key(&id) {
            return id;
        }
        let list = match kind {
            "Deployment" => &self.inputs.deployments,
            "StatefulSet" => &self.inputs.stateful_sets,
            "DaemonSet" => &self.inputs.daemon_sets,
            _ => &Vec::new(),
        };
        let object = list
            .iter()
            .find(|o| ns_of(o) == ns && name_of(o) == name)
            .map(|o| o.as_ref());
        let mut node = Node::new(&id, Kind::Workload, kind, Some(ns), name);
        if let Some(o) = object {
            let (ready, wanted) = match kind {
                "DaemonSet" => (
                    int_at(o, "/status/numberReady"),
                    int_at(o, "/status/desiredNumberScheduled"),
                ),
                _ => (
                    int_at(o, "/status/readyReplicas"),
                    o.pointer("/spec/replicas")
                        .and_then(Value::as_i64)
                        .unwrap_or(1),
                ),
            };
            node.info = format!("{ready}/{wanted} ready");
            if wanted > 0 && ready == 0 {
                node.issue(Health::Broken, format!("{kind} has no ready replicas"));
            } else if ready < wanted {
                node.issue(
                    Health::Warn,
                    format!("{ready} of {wanted} replicas are ready"),
                );
            }
            if o.pointer("/spec/paused").and_then(Value::as_bool) == Some(true) {
                node.issue(Health::Warn, "Rollout is paused");
            }
            if array_at(o, "/status/conditions").iter().any(|c| {
                str_at(c, "/type") == "Progressing"
                    && str_at(c, "/status") == "False"
                    && str_at(c, "/reason") == "ProgressDeadlineExceeded"
            }) {
                node.issue(Health::Broken, "Rollout failed: ProgressDeadlineExceeded");
            }
        }
        self.add(node)
    }

    // ---- Secrets and certificates -------------------------------------------------------

    fn secret_node(&mut self, ns: &str, name: &str) -> NodeId {
        let id = format!("secret/{ns}/{name}");
        let node = Node::new(&id, Kind::Secret, "Secret", Some(ns), name);
        self.add(node)
    }

    /// Judges every Secret node, and adds the cert-manager objects behind it.
    fn secrets(&mut self) {
        let ids: Vec<NodeId> = self
            .graph
            .nodes
            .values()
            .filter(|n| n.kind == Kind::Secret)
            .map(|n| n.id.clone())
            .collect();
        for id in ids {
            self.secret(&id);
        }
    }

    fn secret(&mut self, id: &str) {
        let Some(node) = self.graph.node(id) else {
            return;
        };
        let ns = node.namespace.clone().unwrap_or_default();
        let name = node.name.clone();
        let hosts: Vec<String> = self
            .tls_hosts
            .get(id)
            .map(|h| h.iter().cloned().collect())
            .unwrap_or_default();

        // The cert-manager Certificate that keeps it, found through the Secret.
        let certificate = self
            .inputs
            .certificates
            .iter()
            .find(|c| ns_of(c) == ns && str_at(c, "/spec/secretName") == name)
            .cloned();
        let cert_ready = certificate.as_ref().map(|c| certificate_state(c));

        let meta = self.secrets.get(&key(&ns, &name)).copied();
        let lookup = self.inputs.certs.get(&key(&ns, &name));
        let mut issues: Vec<(Health, String)> = Vec::new();
        let mut info = String::new();
        let mut summary = None;
        let mut facts: Vec<(&str, String)> = Vec::new();

        let missing = meta.is_none()
            && (matches!(lookup, Some(CertLookup::Missing))
                || (self.inputs.secrets_loaded && lookup.is_none()));
        if missing {
            info = "not found".into();
            let why = match &cert_ready {
                Some((_, msg)) if !msg.is_empty() => {
                    format!("Secret {name} doesn't exist yet: Certificate says {msg}")
                }
                Some(_) => {
                    format!("Secret {name} doesn't exist yet: cert-manager hasn't issued it")
                }
                None => format!("Secret {name} doesn't exist"),
            };
            issues.push((Health::Broken, why));
        } else {
            if let Some(meta) = meta {
                let ty = str_at(meta, "/type");
                // Metadata-only objects carry no type: the full read judges it.
                if !ty.is_empty() && ty != "kubernetes.io/tls" {
                    issues.push((
                        Health::Broken,
                        format!("Secret type is {ty:?}, not kubernetes.io/tls"),
                    ));
                }
            }
            match lookup {
                Some(CertLookup::Found(cert)) => {
                    info = self.expiry_text(cert);
                    issues.extend(self.cert_issues(cert, &hosts));
                    facts.push(("Subject", cert.subject.clone()));
                    facts.push(("Issuer", cert.issuer.clone()));
                    facts.push(("Names", cert.names.join(", ")));
                    facts.push(("Valid until", cert.not_after_date()));
                    facts.push(("Fingerprint", cert.fingerprint.clone()));
                    summary = Some(cert.clone());
                }
                Some(CertLookup::Unreadable) => {
                    info = "can't read".into();
                    issues.push((
                        Health::Unreadable,
                        "No permission to read this Secret".into(),
                    ));
                }
                Some(CertLookup::Failed(why)) => {
                    info = "can't read".into();
                    issues.push((
                        Health::Unreadable,
                        format!("Couldn't read this Secret: {why}"),
                    ));
                }
                Some(CertLookup::NoCertificate) => {
                    info = "no tls.crt".into();
                    issues.push((Health::Broken, "The Secret has no tls.crt".into()));
                }
                Some(CertLookup::Invalid(why)) => {
                    info = "invalid".into();
                    issues.push((
                        Health::Broken,
                        format!("tls.crt isn't a certificate: {why}"),
                    ));
                }
                Some(CertLookup::WrongType(ty)) => {
                    info = "wrong type".into();
                    issues.push((
                        Health::Broken,
                        format!("Secret type is {ty:?}, not kubernetes.io/tls"),
                    ));
                }
                Some(CertLookup::Missing) | None => {
                    if meta.is_some() {
                        info = "present".into();
                    }
                }
            }
        }
        if !hosts.is_empty() {
            facts.push(("Hosts", hosts.join(", ")));
        }
        if let Some(node) = self.graph.node_mut(id) {
            node.info = info;
            node.cert = summary;
            for (k, v) in facts {
                node.fact(k, v);
            }
            for (health, message) in issues {
                node.issue(health, message);
            }
        }
        if let Some(certificate) = certificate {
            self.certificate(id, &certificate);
        }
    }

    /// `expires in 40 days`, `expired 3 days ago`.
    fn expiry_text(&self, cert: &CertSummary) -> String {
        let days = cert.days_left(self.options.now);
        if days < 0 {
            format!("expired {} days ago", -days)
        } else {
            format!("expires in {days} days")
        }
    }

    /// What is wrong with a certificate: expired, about to expire, not valid yet, not covering
    /// a host it has to serve.
    fn cert_issues(&self, cert: &CertSummary, hosts: &[String]) -> Vec<(Health, String)> {
        let mut issues = Vec::new();
        let days = cert.days_left(self.options.now);
        if days < 0 {
            issues.push((
                Health::Broken,
                format!("Certificate expired on {}", cert.not_after_date()),
            ));
        } else if days < self.options.cert_warn_days {
            issues.push((
                Health::Warn,
                format!(
                    "Certificate expires on {} ({days} days)",
                    cert.not_after_date()
                ),
            ));
        }
        if cert.not_before > self.options.now {
            issues.push((Health::Broken, "Certificate isn't valid yet".to_string()));
        }
        let uncovered = certs::uncovered(&cert.names, hosts.iter());
        if !uncovered.is_empty() {
            issues.push((
                Health::Warn,
                format!("Certificate doesn't cover {}", uncovered.join(", ")),
            ));
        }
        issues
    }

    fn certificate(&mut self, secret_id: &str, certificate: &Value) {
        let ns = ns_of(certificate).to_string();
        let name = name_of(certificate).to_string();
        let id = format!("cert/{ns}/{name}");
        let mut node = Node::new(&id, Kind::Certificate, "Certificate", Some(&ns), &name);
        let (health, message) = certificate_state(certificate);
        node.info = match health {
            Health::Ok => "Ready".into(),
            _ if message.is_empty() => "not ready".into(),
            _ => "not ready".into(),
        };
        if health != Health::Ok {
            node.issue(
                health,
                if message.is_empty() {
                    "Certificate isn't ready".to_string()
                } else {
                    format!("Certificate isn't ready: {message}")
                },
            );
        }
        let dns: Vec<String> = array_at(certificate, "/spec/dnsNames")
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        node.fact("Names", dns.join(", "));
        node.fact("Not after", str_at(certificate, "/status/notAfter"));
        node.fact("Renewal", str_at(certificate, "/status/renewalTime"));
        // The expiry from the Certificate, when the Secret couldn't be read.
        if let Ok(not_after) = str_at(certificate, "/status/notAfter").parse::<jiff::Timestamp>() {
            let days = (not_after.as_second() - self.options.now).div_euclid(86_400);
            if days < 0 {
                node.issue(
                    Health::Broken,
                    format!("Certificate expired {} days ago", -days),
                );
            } else if days < self.options.cert_warn_days {
                node.issue(Health::Warn, format!("Certificate expires in {days} days"));
            }
        }
        self.add(node);
        self.graph.connect(
            Edge::new(secret_id, &id, EdgeKind::ManagedBy).label("managed by cert-manager"),
        );

        // The issuer.
        let issuer_name = str_at(certificate, "/spec/issuerRef/name");
        let issuer_kind = match str_at(certificate, "/spec/issuerRef/kind") {
            "" => "Issuer",
            k => k,
        };
        let issuer_group = match str_at(certificate, "/spec/issuerRef/group") {
            "" => "cert-manager.io",
            g => g,
        };
        if !issuer_name.is_empty() {
            let issuer_ns = if issuer_kind == "Issuer" {
                ns.as_str()
            } else {
                ""
            };
            let iid = format!("issuer/{issuer_ns}/{issuer_kind}/{issuer_name}");
            let mut inode = Node::new(
                &iid,
                Kind::Issuer,
                issuer_kind,
                (!issuer_ns.is_empty()).then_some(issuer_ns),
                issuer_name,
            );
            if issuer_group == "cert-manager.io" {
                let object = self.inputs.issuers.iter().find(|i| {
                    name_of(i) == issuer_name
                        && match issuer_kind {
                            "Issuer" => ns_of(i) == ns,
                            _ => ns_of(i).is_empty(),
                        }
                });
                match object {
                    Some(i) => {
                        let ready = array_at(i, "/status/conditions")
                            .iter()
                            .find(|c| str_at(c, "/type") == "Ready");
                        match ready {
                            Some(c) if str_at(c, "/status") == "True" => {
                                inode.info = "Ready".into()
                            }
                            Some(c) => {
                                inode.info = "not ready".into();
                                inode.issue(
                                    Health::Broken,
                                    format!("{issuer_kind} isn't ready: {}", str_at(c, "/message")),
                                );
                            }
                            None => inode.info = "no status".into(),
                        }
                        let kind = ["acme", "ca", "vault", "selfSigned", "venafi"]
                            .into_iter()
                            .find(|k| i.pointer(&format!("/spec/{k}")).is_some())
                            .unwrap_or("");
                        inode.fact("Type", kind);
                    }
                    None => {
                        inode.info = "not found".into();
                        inode.issue(
                            Health::Warn,
                            format!("{issuer_kind} {issuer_name} doesn't exist"),
                        );
                    }
                }
            } else {
                inode.info = issuer_group.to_string();
            }
            self.add(inode);
            self.graph
                .connect(Edge::new(&id, &iid, EdgeKind::IssuedBy).label("issued by"));
        }

        // ACME challenges that hold a Certificate that isn't ready.
        if health != Health::Ok {
            for challenge in &self.inputs.challenges {
                let state = str_at(challenge, "/status/state");
                if ns_of(challenge) != ns
                    || matches!(state, "valid" | "ready")
                    || !dns.iter().any(|d| d == str_at(challenge, "/spec/dnsName"))
                {
                    continue;
                }
                let cid = format!("challenge/{ns}/{}", name_of(challenge));
                let mut cn = Node::new(
                    &cid,
                    Kind::Challenge,
                    "Challenge",
                    Some(&ns),
                    name_of(challenge),
                );
                cn.info = if state.is_empty() {
                    "pending".into()
                } else {
                    state.to_string()
                };
                cn.fact("Type", str_at(challenge, "/spec/type"));
                cn.fact("Domain", str_at(challenge, "/spec/dnsName"));
                let reason = str_at(challenge, "/status/reason");
                let bad = matches!(state, "invalid" | "errored" | "expired");
                if !reason.is_empty() || bad {
                    cn.issue(
                        if bad { Health::Broken } else { Health::Warn },
                        format!("Challenge {state}: {reason}"),
                    );
                }
                self.add(cn);
                self.graph
                    .connect(Edge::new(&id, &cid, EdgeKind::Blocks).label("waiting for"));
            }
        }
    }
}

// ---- helpers ------------------------------------------------------------------------------

enum PortRef {
    Number(i64),
    Name(String),
}

impl PortRef {
    fn text(&self) -> String {
        match self {
            PortRef::Number(n) => n.to_string(),
            PortRef::Name(n) => n.clone(),
        }
    }
}

/// Whether a Route's `targetPort` is what one of the Service's ports forwards to: a number
/// matches a `targetPort` (or the `port` itself when there is none), a name a port's name.
fn targets_port(service: &Value, port: &PortRef) -> bool {
    array_at(service, "/spec/ports").iter().any(|p| match port {
        PortRef::Number(n) => match p.get("targetPort") {
            Some(Value::Number(t)) => t.as_i64() == Some(*n),
            // A named target port can't be compared with a number here.
            Some(Value::String(_)) => true,
            _ => int_at(p, "/port") == *n,
        },
        PortRef::Name(name) => str_at(p, "/name") == name,
    })
}

fn has_port(service: &Value, port: &PortRef) -> bool {
    array_at(service, "/spec/ports").iter().any(|p| match port {
        PortRef::Number(n) => int_at(p, "/port") == *n,
        PortRef::Name(name) => str_at(p, "/name") == name,
    })
}

fn pod_ready(pod: &Value) -> bool {
    array_at(pod, "/status/conditions")
        .iter()
        .any(|c| str_at(c, "/type") == "Ready" && str_at(c, "/status") == "True")
}

/// `Running`, `CrashLoopBackOff`, `Terminating`…
fn pod_state(pod: &Value) -> (String, Health) {
    if pod.pointer("/metadata/deletionTimestamp").is_some() {
        return ("Terminating".into(), Health::Warn);
    }
    for status in array_at(pod, "/status/containerStatuses")
        .iter()
        .chain(array_at(pod, "/status/initContainerStatuses"))
    {
        let waiting = str_at(status, "/state/waiting/reason");
        if !waiting.is_empty() && waiting != "PodInitializing" {
            return (waiting.to_string(), Health::Broken);
        }
        let terminated = str_at(status, "/state/terminated/reason");
        if !terminated.is_empty() && terminated != "Completed" {
            return (terminated.to_string(), Health::Broken);
        }
    }
    let phase = str_at(pod, "/status/phase");
    let health = match phase {
        "Running" if pod_ready(pod) => Health::Ok,
        "Running" => Health::Warn,
        "Succeeded" => Health::Ok,
        "Failed" => Health::Broken,
        _ => Health::Warn,
    };
    let phase = match phase {
        "" => "Unknown",
        "Running" if !pod_ready(pod) => "Not ready",
        other => other,
    };
    (phase.to_string(), health)
}

/// A cert-manager Certificate's `Ready` condition: its health and the message.
fn certificate_state(certificate: &Value) -> (Health, String) {
    let ready = array_at(certificate, "/status/conditions")
        .iter()
        .find(|c| str_at(c, "/type") == "Ready");
    match ready {
        Some(c) if str_at(c, "/status") == "True" => (Health::Ok, String::new()),
        Some(c) => (Health::Broken, str_at(c, "/message").to_string()),
        None => (Health::Warn, "no status yet".into()),
    }
}

/// The message of the first false condition, else the state.
fn gateway_message(conditions: &[kubyl_resources_core::dra::Condition], state: &str) -> String {
    conditions
        .iter()
        .find(|c| c.is_false() && !c.message.is_empty())
        .map(|c| format!("{state}: {}", c.message))
        .unwrap_or_else(|| state.to_string())
}

/// Whether a listener can take this route: protocol, kinds, namespace and host name.
fn listener_takes(
    listener: &gateway::Listener,
    raw: Option<&Value>,
    route: &Route,
    gateway_ns: &str,
    namespace_labels: Option<&crate::policy::Labels>,
) -> bool {
    let protocol_ok = match route.kind.as_str() {
        "HTTPRoute" | "GRPCRoute" => matches!(listener.protocol.as_str(), "HTTP" | "HTTPS"),
        "TLSRoute" => listener.protocol == "TLS",
        "TCPRoute" => matches!(listener.protocol.as_str(), "TCP" | "TLS"),
        "UDPRoute" => listener.protocol == "UDP",
        _ => true,
    };
    if !protocol_ok {
        return false;
    }
    // `allowedRoutes.kinds`, when set, narrows it.
    if let Some(kinds) = raw
        .and_then(|l| l.pointer("/allowedRoutes/kinds"))
        .and_then(Value::as_array)
        && !kinds.is_empty()
        && !kinds.iter().any(|k| str_at(k, "/kind") == route.kind)
    {
        return false;
    }
    // Same namespace by default; All allows others; Selector asks the Namespace's labels, and
    // counts as allowed while those aren't known (the controller's status then decides).
    if listener.allowed_namespaces == "Same" && route.namespace != gateway_ns {
        return false;
    }
    if listener.allowed_namespaces == "Selector"
        && let Some(selector) = raw.and_then(|l| l.pointer("/allowedRoutes/namespaces/selector"))
        && let Some(labels) = namespace_labels
        && !crate::policy::selector_matches(selector, labels)
    {
        return false;
    }
    if !listener.hostname.is_empty() && !route.hostnames.is_empty() {
        return route
            .hostnames
            .iter()
            .any(|h| hostnames_overlap(&listener.hostname, h));
    }
    true
}

/// Whether two host names (either may be `*.example.com`) can match the same host.
/// The hostname both accept, if any: the exact one, or the more specific wildcard.
fn hostname_intersection(a: &str, b: &str) -> Option<String> {
    if !hostnames_overlap(a, b) {
        return None;
    }
    let wild = |w: &str| w.starts_with("*.");
    Some(match (wild(a), wild(b)) {
        (true, false) => b.to_string(),
        (false, _) => a.to_string(),
        (true, true) => {
            if a.len() >= b.len() {
                a.to_string()
            } else {
                b.to_string()
            }
        }
    })
}

fn hostnames_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
    if a == b {
        return true;
    }
    let tail = |w: &str| w.strip_prefix("*.").map(String::from);
    match (tail(&a), tail(&b)) {
        (Some(x), Some(y)) => {
            x == y || x.ends_with(&format!(".{y}")) || y.ends_with(&format!(".{x}"))
        }
        (Some(x), None) => b.ends_with(&format!(".{x}")),
        (None, Some(y)) => a.ends_with(&format!(".{y}")),
        (None, None) => false,
    }
}

// ---- Start ---------------------------------------------------------------------------------

/// Keeps the paths that touch the start: everything upstream (towards the client) and downstream
/// (towards the Pods) of it, but not the siblings that only share a hop with it. A Gateway that
/// serves many namespaces, or one ClusterIssuer, doesn't pull the rest of the cluster in.
fn restrict(graph: Graph, start: &Start) -> Graph {
    let seeds: Vec<NodeId> = match start {
        Start::Namespace(None) => return graph,
        Start::Namespace(Some(ns)) => graph
            .nodes
            .values()
            .filter(|n| {
                matches!(
                    n.kind,
                    Kind::Ingress
                        | Kind::Gateway
                        | Kind::Listener
                        | Kind::Route
                        | Kind::Service
                        | Kind::Backend
                ) && n.namespace.as_deref() == Some(ns)
            })
            .map(|n| n.id.clone())
            .collect(),
        Start::Object {
            kind,
            namespace,
            name,
        } => graph
            .nodes
            .values()
            .filter(|n| {
                if kind == "Pod" {
                    // A Pod is found through the group it belongs to.
                    n.kind == Kind::Pods
                        && n.namespace == *namespace
                        && n.pods.iter().any(|p| p.name == *name)
                } else {
                    n.api_kind == *kind && n.name == *name && n.namespace == *namespace
                }
            })
            .map(|n| n.id.clone())
            .collect(),
    };
    let flows = |e: &&Edge| !is_tls_edge(e.kind);
    let mut seen: HashSet<NodeId> = HashSet::new();
    // Downstream, then upstream, each on its own: a node found upstream doesn't lead down again.
    for downstream in [true, false] {
        let mut queue: VecDeque<NodeId> = seeds.iter().cloned().collect();
        let mut walked: HashSet<NodeId> = HashSet::new();
        while let Some(id) = queue.pop_front() {
            if !walked.insert(id.clone()) {
                continue;
            }
            seen.insert(id.clone());
            for edge in graph.edges.iter().filter(flows) {
                if downstream && edge.from == id {
                    queue.push_back(edge.to.clone());
                } else if !downstream && edge.to == id {
                    queue.push_back(edge.from.clone());
                }
            }
        }
    }
    // The certificates of what stays: the Secret a hop terminates TLS with, then its chain.
    let mut queue: VecDeque<NodeId> = graph
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::TerminatesTls && seen.contains(&e.from))
        .map(|e| e.to.clone())
        .collect();
    while let Some(id) = queue.pop_front() {
        if !seen.insert(id.clone()) {
            continue;
        }
        for edge in graph
            .edges
            .iter()
            .filter(|e| is_tls_edge(e.kind) && e.kind != EdgeKind::TerminatesTls)
        {
            if edge.from == id {
                queue.push_back(edge.to.clone());
            }
        }
    }
    Graph {
        nodes: graph
            .nodes
            .into_iter()
            .filter(|(id, _)| seen.contains(id))
            .collect(),
        edges: graph
            .edges
            .into_iter()
            .filter(|e| seen.contains(&e.from) && seen.contains(&e.to))
            .collect(),
    }
}

fn is_tls_edge(kind: EdgeKind) -> bool {
    matches!(
        kind,
        EdgeKind::TerminatesTls | EdgeKind::ManagedBy | EdgeKind::IssuedBy | EdgeKind::Blocks
    )
}
