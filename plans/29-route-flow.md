# Phase 29: Route flow (Ingress and Gateway API from the client to the Pods, with certificates and traffic stats)

**Status:** implemented on `phase/29-route-flow`; the graph, certificates, stats and the agent tool are checked against a live kind cluster, the tab itself still wants a look in the running app
**Depends on:** 02 (sidebar view rows), 05 (details), 07 (`kubyl_metrics`: Prometheus discovery and PromQL), 16 (`kubyl_netflow` topology widgets), 24 (Gateway API in `kubyl_resources_core::gateway`); `kubyl_xray_core` (Service → workload → Pods)
**Owns:** `kubyl_routeflow_core`, `kubyl_routeflow` (new); small commits in `kubyl_explorer` ("Show flow" in the details of Ingress, Gateway, routes, Service), `kubyl_palette` (`:flow`), `kubyl_metrics_core` (shared query helpers, if the adapters need them), `kubyl_settings_core` (`routeflow` section), `kubyl_mcp_core` (a `route_flow` read tool, last step)

## Goal

One view that answers "why doesn't traffic reach my Pods?" and "what does this route do?" as a flow graph, left to right:

```
Client / host -> Ingress | Gateway + Listener -> Route (match rules) -> Service:port -> Deployment -> ReplicaSet -> Pods (xN ready)
                      \-> TLS Secret <- Certificate <- Issuer
```

1. **Graph:** every Ingress and every Gateway API route (HTTP, GRPC, TLS, TCP, UDP), with the traffic split, down to the Pods. Broken links are marked where they break.
2. **Certificates:** the TLS Secrets of Ingresses and Listeners, cert-manager Certificates and Issuers, with expiry and host coverage.
3. **Stats:** requests per second, status classes, latency and bytes per route and service, read from the controller's metrics in Prometheus, where the controller has them.

Out of scope (later phases): service-mesh routes (Istio VirtualService, Traefik IngressRoute, Contour HTTPProxy; the adapter trait leaves room), BackendTLSPolicy and mesh mTLS, cloud load balancer metrics (CloudWatch, Cloud Monitoring), Tekton.

## Design

### Model (`kubyl_routeflow_core::model`)

- `Node { id, kind, name, namespace, health, facts }` with kinds `Entry` (host, or the Service's LoadBalancer/NodePort address), `Ingress`, `Gateway`, `Listener`, `Route(kind)`, `Rule` (match: host, path, method, headers), `Service` (+ port), `Workload(kind)`, `ReplicaSet`, `Pods` (a group: ready/total, expandable to single Pods), `Secret`, `Certificate`, `Issuer`.
- `Edge { from, to, kind, weight, health }` with kinds `routes-to`, `terminates-tls`, `issued-by`, `owns`, `selects`; `weight` is the configured backend weight.
- `Health` is `Ok | Warn | Broken | Unknown | Unreadable`. `Unknown` and `Unreadable` (RBAC) are grey, not errors.
- A graph is built **from cached objects** (`Inputs`, like `kubyl_xray_core::build::Inputs`) so it needs no extra API calls. Objects the cache doesn't hold (cert-manager kinds when not installed) are simply absent; a missing CRD is not an error.
- Entry points: `for_route(obj)`, `for_gateway`, `for_ingress`, `for_service` (what points at this Service) and `for_namespace` (all routes). The view always shows the whole connected component of the start object, so one Service with three routes shows all three.

### Sources

- **Ingress:** `rules[].host`, `http.paths[]` (path, pathType, backend service/port or resource), `defaultBackend`, `tls[]` (`hosts`, `secretName`), `ingressClassName` or the legacy annotation → IngressClass `spec.controller`.
- **Gateway API:** GatewayClass (`controllerName`), Gateway listeners (protocol, port, hostname, `tls.mode`, `certificateRefs`, `allowedRoutes`), the five route kinds with `parentRefs` (incl. `sectionName`/`port`), `rules[].matches`, `backendRefs[]` (weight, port), status (`parents[].conditions`: `Accepted`, `ResolvedRefs`). Backends and certificates in other namespaces count only with a matching ReferenceGrant (`kubyl_resources_core::gateway` already knows the grants). TLS `Passthrough` has no Secret on the Listener.
- **Service → Pods:** reuse `kubyl_xray_core` (selector, owner chain to Deployment/ReplicaSet/StatefulSet/DaemonSet); ExternalName Services end in an `Entry` node (the external name). EndpointSlices decide "no ready endpoints".
- **Certificates:** Secrets (`kubernetes.io/tls`), cert-manager `Certificate` (`secretName`, `issuerRef`, status `notAfter`, `renewalTime`, `Ready`), `Issuer`/`ClusterIssuer`. The Certificate is found through its target Secret, **not** through the `cert-manager.io/*issuer` annotations (those only make cert-manager create it). With ACME, the CertificateRequest/Order/Challenge show as an expandable group when the Certificate isn't Ready.

### Health rules (`health.rs`, one function per rule, each with a readable message)

Route not `Accepted` or `ResolvedRefs=False` (with the controller's reason) · parent Gateway/Listener missing or not matching hostname or `allowedRoutes` · backend Service missing · backend blocked by a missing ReferenceGrant · Service port not found · Service without ready endpoints · Pods not ready (CrashLoop, pending) · Ingress class without a running controller · TLS Secret missing, wrong type, no `tls.crt` · certificate expired, expiring (< 14 days, `routeflow.cert_warn_days`), host not covered by the SANs (wildcards honoured) · Certificate not Ready (with the condition's message) · weights that sum to 0.

The first broken node on a path is highlighted; "problems first" in the details lists them in path order.

### Certificates and Secrets (privacy)

- Only `tls.crt` is read (public part), parsed in `certs.rs` with a permissive-licence X.509 parser (candidate: `x509-parser`, MIT/Apache-2.0; check `cargo deny` before adding). `tls.key`, `ca.crt`, and any other key are never read into a model.
- The model stores derived fields only: not before/after, SANs, issuer CN, serial and SHA-256 fingerprint. No raw PEM in the graph, in logs, in `state.json` or in the MCP tool's answer. Tests assert that a graph built from a Secret with a recognisable key contains no part of the key or of the PEM.
- No permission to read Secrets → the node is `Unreadable` (grey, "can't read this Secret") and the rest of the graph is unaffected. A Certificate (cert-manager) still shows its status without the Secret.

### Stats (`stats/`, one adapter per controller)

```rust
trait StatsAdapter {
    fn controller(&self) -> &'static str;                  // spec.controller / controllerName it serves
    fn detect(&self, controller: &str) -> bool;
    fn queries(&self, target: &Target, window: Window) -> Vec<Query>;   // PromQL templates
    fn map(&self, samples: &Samples, graph: &Graph) -> BTreeMap<NodeId, RouteStats>;
}
struct RouteStats { rps, error_rate, status: {c2xx,c3xx,c4xx,c5xx}, p50, p95, p99, bytes_in, bytes_out, scope: Scope }
enum Scope { Route, Service }   // what the controller can tell: per route or only per backend
```

- **Detection:** from `IngressClass.spec.controller` or `GatewayClass.spec.controllerName`; an unknown controller has no adapter and no stats (no message, the graph works). Several controllers in one cluster each get their own stats.
- **Source:** the Prometheus that `kubyl_metrics_core::discover` already finds (same client, same port-forward and auth). No Prometheus → no stats. No second scraping path, and no log parsing.
- **Honest scope:** `RouteStats.scope` says whether numbers belong to the route or only to the backend Service (shown as "service-wide" in the UI). A series that can't be attributed to exactly one node (two routes on one Service in Traefik or Envoy) is dropped, not split or guessed.
- **Adapters, in this order** (metric and label names are written from memory here and **must be checked against the controllers' current docs and a live cluster before the adapter is done**):
  1. `ingress_nginx`: `nginx_ingress_controller_requests` (labels `ingress`, `namespace`, `service`, `status`, `host`, `path`), `…_request_duration_seconds`, `…_bytes_sent`, `…_request_size`. Per route.
  2. `envoy`: Envoy Gateway, Contour, Cilium and Istio gateways: `envoy_cluster_upstream_rq*`, `envoy_http_downstream_rq*`, cluster name → Namespace/Service/port per implementation (the naming differs; one mapping per controller). Per backend, per route where the implementation labels it.
  3. `traefik`: `traefik_service_requests_total` (`service`, `code`, `method`), `traefik_router_*`, duration histograms; names like `ns-name-port@kubernetescrd` are mapped back to objects.
  4. `istio` (`istio_requests_total`, `destination_service`, `response_code`) and `haproxy`: after the first three, if wanted.
- **Windows:** 5 minutes (default), 1 hour, 24 hours; `rate()` over a window that matches the scrape interval. Queries run on demand for the graph on screen only, refreshed every 15 s while visible (like the metrics columns), cancelled when the tab closes.
- **Labels with identifiers:** the top-paths table (`path` label) is shown only in the detail panel and, with a path-cardinality cap (`routeflow.max_paths`, default 50), the rest becomes "other".

### UI (`kubyl_routeflow`)

- A **Route flow** view under each cluster's Network group (sidebar row next to Network flows) and a "Show flow" action in the details of Ingress, Gateway, the route kinds and Service. Palette: `:flow` (current selection or namespace), `:flow <kind> <name>`.
- Layout: layered left to right, ranked by kind (columns above), edges as orthogonal lines, a TLS lane under the entry (Secret → Certificate → Issuer). Reuse the pan/zoom and node widgets of `kubyl_netflow::view::topology` where they fit; the layout itself is GPUI-free (`layout.rs`) and tested.
- Nodes: kind icon, name, status dot (`Health`), one facts line (host/path, port, ready/total, days left). Pods collapse to "x3 ready" and expand on click. Edges carry the match and the weight; with stats, line width follows traffic and the weight is shown next to the real share. A split that differs from the weights is flagged.
- Stats on nodes: req/s, a 2xx/4xx/5xx bar, error rate; latency percentiles and bytes in the detail panel; a "service-wide" tag when `Scope::Service`.
- Selecting a node opens its normal details in the inspector (the existing views). Right-click and keys: open YAML, logs of the Pods, port-forward to the Service, copy URL (host + path).
- Filters: namespace, host, "problems only" chip, class/controller. Empty state: "No routes in this namespace", with "Show all namespaces". No Gateway API CRDs → only Ingresses, no message.
- Everything live: the graph rebuilds from the watch caches; layout changes animate no more than a short fade, positions stay stable between updates (the same node keeps its place).
- Theme colours from `KColors` via the shared `kubyl_ui` helpers, status as dot plus text, TLS lane in tertiary text. Mockup: `design/mockups/11-route-flow.html` (Graphite and Paper), added in step 1 and kept in sync with `build.py`.

### Settings (`routeflow` section)

`routeflow.cert_warn_days` (14), `routeflow.stats` (`auto | off`, default `auto`), `routeflow.stats_window` (`5m | 1h | 24h`), `routeflow.max_paths` (50), `routeflow.show_pods` (`collapsed | expanded`).

### Agent tool

A read tool `route_flow` in `kubyl_mcp_core` (input: kind, name, namespace; output: the graph as text, nodes and edges with health messages, stats when present). Same masking and size cap as the other read tools; certificate nodes carry the derived fields only. The tool is added last and needs no approval.

## Order and tasks

Graph first, certificates second, stats third. Each step ends green (`cargo fmt`, `clippy -D warnings`, tests) with its own commit.

1. [ ] (not done, see the Handoff log) Mockup `11-route-flow.html` (both themes; a healthy HTTPRoute split, a broken Ingress, a TLS lane); decide the layout of nodes and edges there
2. [x] `kubyl_routeflow_core`: model, `Inputs`, Ingress → Service → Pods (reusing `kubyl_xray_core`), health rules for the path, layout, `for_ingress`/`for_service`/`for_namespace`; unit tests on fixtures
3. [x] Gateway API: GatewayClass, Gateway, Listener, the five route kinds, `parentRefs`, `backendRefs` with weights, ReferenceGrants, status conditions; fixtures per route kind (HTTP, GRPC, TLS passthrough and terminate, TCP, UDP)
4. [x] `kubyl_routeflow`: view, sidebar row, "Show flow" in the details, `:flow`, filters, empty states, settings; the old netflow widgets are reused, not copied
5. [x] Certificates: Secret parsing (`certs.rs`, `cargo deny` check of the parser), cert-manager Certificate/Issuer, expiry and SAN checks, ACME group, the `Unreadable` state; test that no key material reaches the model
6. [x] Stats framework: `StatsAdapter`, `RouteStats`, windows, demand-driven refresh through `kubyl_metrics_core`, tests with a fake Prometheus
7. [x] Adapter `ingress_nginx`, checked against a live ingress-nginx; then `envoy` (Envoy Gateway first), then `traefik`; one setup script per controller in `script/` (`routeflow-dev.sh`, with a kind cluster, cert-manager, a sample app and traffic)
8. [x] Stats in the UI (node numbers, bar, edge width, service-wide tag, detail panel, top paths with the cap)
9. [x] `route_flow` MCP tool and its test (graph text, masking, no key material)
10. [x] Live tests on `script/routeflow-dev.sh`: a healthy route per controller, a Service without endpoints, a missing ReferenceGrant, an expired and an expiring certificate, a hostname outside the SANs, a 70/30 split with real traffic
11. [x] README: phase row, a row in the decision table ("Route flow": sources, health rules, the Secret rule, the adapter contract and detection), the `routeflow` settings

## Open questions

- **Which controllers do you run?** The order of the adapters in step 7 follows what we can test against a real cluster.
- **Layout engine:** a small layered layout of our own (`layout.rs`) is planned, since the graphs are small and layered. If large namespaces (hundreds of routes) are slow, `for_namespace` could fall back to a list grouped by Gateway or Ingress. Decide after step 4.
- **Istio and HAProxy adapters** (step 7.4) and mesh routes: next phase or later?

## Definition of done

The global definition of done in `plans/README.md`, plus: no code in `*_core` depends on `gpui`; the graph builds without Prometheus, without cert-manager, without Gateway API CRDs and without permission to read Secrets; `tls.key` is never read; every adapter has a live check against its controller recorded in the Handoff log.

## Handoff log

**2026-12-19.** One commit per step on `phase/29-route-flow`.

- **Where things are:** `kubyl_routeflow_core` (`build.rs` the graph, `certs.rs`, `layout.rs`, `stats.rs` and `stats/{nginx,envoy,traefik}.rs`, `text.rs`, `settings.rs`), `kubyl_routeflow` (`view.rs`: the tab; `lib.rs`: init, the sidebar row, the actions), `kubyl_mcp_core::routeflow` (the `route_flow` tool). `script/routeflow-dev.sh` makes the cluster `kubyl-routeflow` (ingress-nginx, Envoy Gateway, Traefik, cert-manager, Prometheus, the `shop` namespace and a load generator). Live tests: `crates/kubyl_mcp_core/tests/routeflow_live.rs` (ignored; the header says how to run it).
- **Changed from the plan:** there are no `Rule` nodes; what a rule matches and its weight sit on the edge. The certificate lane is Secret → Certificate → Issuer (→ Challenge) from left to right under the main flow. No `:flow` inline command: the palette has "Route flow: Open" and "Resource: Route flow" for the selected object (the inline parser belongs to `kubyl_palette_core`). No "Show flow" button in the details panels yet; the row menu and the palette have the action. Secrets are read by name, one `get` per resource version, not through a store (so no Secret data is ever listed); `Inputs` gets the result as `CertLookup`.
- **Found by the live check:** a ServiceMonitor makes Prometheus rename the controllers' own `namespace` and `service` labels to `exported_namespace` and `exported_service` (`stats::own` reads them back; ingress-nginx and Traefik both need it). Envoy Gateway's cluster names are `httproute/<ns>/<name>/rule/<n>` as expected, Envoy's `envoy_cluster_upstream_rq_xx` and Traefik's `traefik_service_requests_total` have the labels the adapters use. A cluster without LoadBalancers never gives Ingresses or Gateways an address, so that isn't a warning. Two controllers in front of one Service add up (`add_service_wide`); a route belongs to one.
- **Not done:** the mockup (`design/mockups/11-route-flow.html`: the page is generated by `build.py`; the tab follows the Network flows topology and the Network row's patterns) and screenshots; comparing the real split of traffic with the Gateway API weights; the Istio and HAProxy adapters; Traefik's Gateway provider and routers; the top-paths table (`routeflow.max_paths` is only a setting); expanding Pods inside the graph (`routeflow.show_pods` is only a setting, the panel lists them); a Mobile counterpart (server and app plans).
- **Tests:** unit tests in the core (graph for every route kind, grants, certificates, expiry, host coverage, no key material in the graph, layout, text, the adapters with series shaped like the live ones), tests of the view's helpers, and the live tests above.

### Follow-up: readability (after the first look at a real cluster)

- The tab opened from the sidebar showed every namespace and laid the graph out as one big
  matrix of global columns. Now: the tab follows the namespace picked in the sidebar (toolbar
  switch "Namespace / All namespaces"); a path is kept when any hop of it is in the namespace,
  walked downstream and upstream separately, so a shared Gateway or a ClusterIssuer doesn't
  pull other namespaces in. Other namespaces' hops are toned down and say where they live.
- Layout is a tidy tree (parent centred over the children it placed, shared hops placed once),
  flowing down by default, switch "Down / Right".
- The certificate lane is folded: the hop that terminates TLS shows a lock with the days left
  (worst state of the Secret, its Certificate and Issuer); the "Certificates" switch (or picking
  a certificate node in the panel) draws the nodes as branches of the hop.

### Follow-up: network policies and one tab per insight view

- `policy.rs` (core): every Pod group gets a verdict for the controllers that send traffic to it
  (found by the labels the common controllers' Pods carry: ingress-nginx, Traefik, Envoy Gateway
  per Gateway, any Gateway proxy labelled `gateway.networking.k8s.io/gateway-name`, HAProxy,
  NGINX Inc.; Cilium's Gateway and Ingress are the `ingress` entity). NetworkPolicy: selector,
  `policyTypes`, `from` peers (namespaceSelector, podSelector, own namespace), ports (numbers,
  ranges, named ports resolved through the Service's Pods). Cilium: `endpointSelector`,
  `fromEndpoints` (namespace label, own namespace by default), `fromEntities`, `toPorts`,
  `ingressDeny` wins. Open = nothing selects the Pods (no badge); Allows; Blocks (a problem on
  the Pod group); Unsure (CIDR rules, L7 rules, controller Pods not found; never a problem).
- The policies are nodes under the Pods, drawn with the "Policies" switch; the shield on the
  Pods card always shows the verdict. Cilium was only checked with unit tests (kind has no
  Cilium); kindnet doesn't enforce NetworkPolicies, so the dev cluster's traffic keeps flowing
  while the graph judges the objects.
- Not done: actual drops from Hubble/Whisker next to the verdict; egress policies; the
  `Source` for Istio sidecars (AuthorizationPolicy is not a NetworkPolicy).
- Single instance: `ViewRegistry::register_single_instance` marks a kind (Security, Events,
  Overview, Alerts, Network flows, Prometheus, Cost, Route flow). `Workspace::open` replaces the
  open tab of such a kind in place (any pane) when the request differs, and the scope pickers do
  the same when only the namespace changes. The Route flow request now has the shape of the
  sidebar's, which it didn't before (that was why it opened a tab on every click).

### Follow-up: OpenShift Routes

- `route.openshift.io/v1` Route is a flow start like an Ingress: host and path from the entry,
  `to` and `alternateBackends` by weight, `port.targetPort` checked against the Service's ports
  (a named one by name; a number against the Service's `targetPort`), the router's
  `Admitted=False` condition as a problem (no status at all is a warning). TLS: edge and
  reencrypt show the certificate, from `externalCertificate` (a Secret node) or inline in
  `spec.tls.certificate` (a Certificate node "in the Route"; `spec.tls.key` is never read, and a
  test checks that it isn't kept); passthrough has none at the router.
- Controller is the OpenShift router: traffic numbers from `haproxy_backend_*` by `route` and
  `namespace` (no quantiles, the router has no histogram), and the router Pods
  (`ingresscontroller.operator.openshift.io/deployment-ingresscontroller`) are the source for
  the network policy verdict.
- **Not run against OpenShift.** The dev cluster only has the Route CRD (pinned to a commit of
  openshift/api, applied on every run of `script/routeflow-dev.sh`) and the router's status is
  patched in by the script. The HAProxy metric and label names are from the router's metrics as
  remembered; the adapter says so. Check them on a real cluster before relying on the numbers.

### Follow-up: "Test URL"

- Toolbar button "Test URL" opens a dialog for a host name or URL (path allowed). The tab then
  shows every namespace and only the paths that take the request; a card at the top left says
  what serves it, what is wrong on the way and which other rules match but lose. "Clear" goes
  back to the namespace graph.
- `trace()` (core) reads the host and path rules the graph keeps on its edges: most specific
  host (exact, wildcard, any), then exact path over the longest prefix (whole path elements),
  per controller (Ingresses), per Gateway (Gateway API routes), per router (OpenShift). Rules
  that also need a header, method or query, and regex paths, are listed as alternatives and
  never win. TCP and UDP routes don't answer an HTTP request.
- A network policy is judged per way in: the Pod group keeps a verdict per source (ingress-nginx,
  the Gateway's proxy, the OpenShift router), so a path through ingress-nginx isn't red because
  the same Pods are blocked for Envoy. A blocked hop is drawn red.
- Not done: scheme/port against the listener (an `http://` request to an HTTPS-only listener),
  Ingress annotations that rewrite paths or redirect, `ImplementationSpecific` regex paths of
  ingress-nginx (`use-regex`), Gateway API rule precedence beyond path (method, header count).
  The `route_flow` tool takes a `url` for the same lookup.

### Follow-up: protocols and ports in the URL test

- The dialog has a protocol (Auto, HTTP, gRPC, TCP, UDP, TLS) and an optional port; a scheme in
  the text (`grpcs://`, `tcp://`, `udp://`, `tls://`, `https://`) says the same, and the dialog
  wins when both are given. `route_flow` takes `protocol` and `port` next to `url`.
- Which route takes which traffic: HTTP (and Auto) Ingress, OpenShift Route, HTTPRoute (and a
  TLSRoute for `https`); gRPC GRPCRoute, whose `method` rule is the path `/<service>/<method>`
  (exact method over service prefix); TCP TCPRoute; UDP UDPRoute; TLS TLSRoute by server name.
  TCP and UDP have no host: the listener's port is what is asked. A Gateway route needs a
  Listener of the right protocol (`https://` only reaches HTTPS listeners, `http://` HTTP ones)
  and, when given, the port; an Ingress or Route is served on 80 and 443.
- When the host is claimed but not for this protocol or port, the note says which route and why
  (`listener tcp is on port 9000`, `Ingress web is served on ports 80 and 443`). A route for any
  host doesn't make that claim.

### Follow-up: polish after a UX/UI review

Screenshots are made with `KUBYL_SCREENSHOT` against the dev cluster (see AGENTS.md), and a
read-only subagent reviewed them. Done: the selected card is panned into view next to the panel;
the graph fits down to 40 % and sits near the top; the result card says how many backends are
blocked, whether a policy can't be judged (amber), shows the weight of each backend and that every
namespace was searched; "nothing serves this" is red; edge labels are a weight badge near the
target (the path is in the panel); dimmed nodes stay readable; Escape closes the dialog, then
the test, then the selection; the shield on Pods only shows "allowed" while testing; names of
hosts and hashes are cut in the middle; the side panel lists policies in their own section,
names the kind of each neighbour and calls a Pod group "Pods (n)"; empty states offer a way out.
Then the rest of the review's ideas: a legend (toolbar switch "Legend", on by default) for
line weights, dashes and shields; a row of tier names above each column; a recent list (last six,
this session only) in the Test URL dialog; the tested host as the entry node of a trace (the
listed host goes to the panel as "Listed as"); the panel's "Traffic from" section with one row per
source and its verdict. "Down" stays the default direction.
