#!/usr/bin/env bash
# A kind cluster `kubyl-routeflow` for the Route flow view (phase 29): ingress-nginx and Envoy
# Gateway (Gateway API experimental channel), Traefik, cert-manager with a self-signed issuer, a
# kube-prometheus-stack that scrapes both controllers, and a `shop` namespace with healthy and
# broken routes and a load generator, so every part of the view has something to show:
#
#   Ingress shop/web          shop.example.test, TLS from cert-manager, class nginx, healthy
#   Ingress shop/broken       a Service without ready Pods, a Service that doesn't exist, a wrong port
#   Ingress shop/soon         a TLS Secret whose certificate expires in 5 days and misses a host
#   Gateway shop/edge         Envoy Gateway: listeners http (80), https (443, cert-manager), tcp (9000)
#   Ingress shop/via-traefik  the same Service through Traefik (class traefik)
#   HTTPRoute shop/web        90/10 split between web and web-canary
#   HTTPRoute shop/cross      a backend in `backend` with no ReferenceGrant (broken), then granted
#   GRPCRoute shop/grpc       to `api`
#   TCPRoute shop/tcp         to `db`
#
# Usage:
#   script/routeflow-dev.sh            create the cluster and everything in it (or update it)
#   script/routeflow-dev.sh --delete   delete the cluster
#
# Needs: docker (running), kind, kubectl, helm, openssl, internet access for the charts and
# images. Never touches a context other than kind-kubyl-routeflow.
set -euo pipefail

CLUSTER="${KUBYL_ROUTEFLOW_CLUSTER:-kubyl-routeflow}"
CONTEXT="kind-${CLUSTER}"
CERT_MANAGER_VERSION="${CERT_MANAGER_VERSION:-v1.21.2}"
GATEWAY_API_VERSION="${GATEWAY_API_VERSION:-v1.3.0}"
ENVOY_GATEWAY_VERSION="${ENVOY_GATEWAY_VERSION:-v1.4.0}"
# The OpenShift Route CRD (openshift/api, Apache-2.0), pinned to a commit.
OPENSHIFT_API_REF="${OPENSHIFT_API_REF:-a9b3f04dd8db4c20aacca607afeff8ddbc25d863}"
INGRESS_NGINX_VERSION="${INGRESS_NGINX_VERSION:-}"
TRAEFIK_VERSION="${TRAEFIK_VERSION:-}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

log() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

for tool in docker kind kubectl helm openssl; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is not installed"
done
docker info >/dev/null 2>&1 || die "docker is not running"

if [[ "${1:-}" == "--delete" ]]; then
  log "Deleting kind cluster $CLUSTER"
  kind delete cluster --name "$CLUSTER"
  exit 0
fi
[[ -z "${1:-}" ]] || die "unknown argument: $1 (use --delete)"

k() { kubectl --context "$CONTEXT" "$@"; }
h() { helm --kube-context "$CONTEXT" "$@"; }

if ! kind get clusters 2>/dev/null | grep -qx "$CLUSTER"; then
  log "Creating kind cluster $CLUSTER"
  kind create cluster --name "$CLUSTER" --wait 180s
fi

log "Installing kube-prometheus-stack (script/prometheus-dev.sh)"
CONTEXT="$CONTEXT" "$HERE/prometheus-dev.sh" >/dev/null
# Prometheus takes every ServiceMonitor and PodMonitor, whatever its labels.
h upgrade kube-prometheus-stack prometheus-community/kube-prometheus-stack -n monitoring \
  --reuse-values \
  --set prometheus.prometheusSpec.serviceMonitorSelectorNilUsesHelmValues=false \
  --set prometheus.prometheusSpec.podMonitorSelectorNilUsesHelmValues=false \
  --wait --timeout 5m >/dev/null

log "Installing cert-manager $CERT_MANAGER_VERSION"
k apply -f "https://github.com/cert-manager/cert-manager/releases/download/${CERT_MANAGER_VERSION}/cert-manager.yaml" >/dev/null
k -n cert-manager rollout status deployment/cert-manager-webhook --timeout=180s >/dev/null
k apply -f - >/dev/null <<'EOF'
apiVersion: cert-manager.io/v1
kind: ClusterIssuer
metadata:
  name: selfsigned
spec:
  selfSigned: {}
EOF

log "Installing Gateway API $GATEWAY_API_VERSION (experimental channel) and Envoy Gateway $ENVOY_GATEWAY_VERSION"
k apply --server-side -f "https://github.com/kubernetes-sigs/gateway-api/releases/download/${GATEWAY_API_VERSION}/experimental-install.yaml" >/dev/null

# OpenShift Routes: only the CRD, there is no router in kind. Applying it again is harmless, so a
# cluster made before this step gets it on the next run.
log "Installing the OpenShift Route CRD"
k apply --server-side -f "https://raw.githubusercontent.com/openshift/api/${OPENSHIFT_API_REF}/route/v1/zz_generated.crd-manifests/routes.crd.yaml" >/dev/null
# The chart also ships the standard-channel Gateway API CRDs, which would replace the
# experimental ones (TCPRoute, TLSRoute, UDPRoute): apply only Envoy Gateway's own CRDs.
h show crds oci://docker.io/envoyproxy/gateway-helm --version "$ENVOY_GATEWAY_VERSION" \
  | python3 -c '
import sys
docs = sys.stdin.read().split("\n---")
print("\n---".join(d for d in docs if "group: gateway.envoyproxy.io" in d))
' | k apply --server-side -f - >/dev/null
h upgrade --install eg oci://docker.io/envoyproxy/gateway-helm --version "$ENVOY_GATEWAY_VERSION" \
  -n envoy-gateway-system --create-namespace --skip-crds --wait --timeout 5m >/dev/null

log "Installing ingress-nginx (metrics on, scraped by Prometheus)"
h repo add ingress-nginx https://kubernetes.github.io/ingress-nginx --force-update >/dev/null
# shellcheck disable=SC2046
h upgrade --install ingress-nginx ingress-nginx/ingress-nginx -n ingress-nginx --create-namespace \
  $([[ -n "$INGRESS_NGINX_VERSION" ]] && printf -- '--version=%s' "$INGRESS_NGINX_VERSION") \
  --set controller.metrics.enabled=true \
  --set controller.metrics.serviceMonitor.enabled=true \
  --set controller.service.type=ClusterIP \
  --set controller.ingressClassResource.default=true \
  --wait --timeout 5m >/dev/null

log "Installing Traefik (class traefik, metrics scraped by Prometheus)"
h repo add traefik https://traefik.github.io/charts --force-update >/dev/null
# shellcheck disable=SC2046
h upgrade --install traefik traefik/traefik -n traefik --create-namespace \
  $([[ -n "$TRAEFIK_VERSION" ]] && printf -- '--version=%s' "$TRAEFIK_VERSION") \
  --set service.spec.type=ClusterIP \
  --set ingressClass.enabled=true --set ingressClass.isDefaultClass=false \
  --set providers.kubernetesIngress.ingressClass=traefik \
  --set metrics.prometheus.serviceMonitor.enabled=true \
  --wait --timeout 5m >/dev/null

log "Creating the shop"
k create namespace shop --dry-run=client -o yaml | k apply -f - >/dev/null
k create namespace backend --dry-run=client -o yaml | k apply -f - >/dev/null

app() { # name replicas [ready: yes|no]
  local name="$1" replicas="$2" ready="${3:-yes}" probe
  if [[ "$ready" == "yes" ]]; then probe="/"; else probe="/never-ready"; fi
  k -n "${NS:-shop}" apply -f - >/dev/null <<EOF
apiVersion: apps/v1
kind: Deployment
metadata: { name: $name }
spec:
  replicas: $replicas
  selector: { matchLabels: { app: $name } }
  template:
    metadata: { labels: { app: $name } }
    spec:
      containers:
        - name: web
          image: nginx:alpine
          ports: [{ name: http, containerPort: 80 }]
          readinessProbe: { httpGet: { path: $probe, port: 80 }, periodSeconds: 3 }
---
apiVersion: v1
kind: Service
metadata: { name: $name }
spec:
  selector: { app: $name }
  ports: [{ name: http, port: 80, targetPort: http }]
EOF
}
app web 2
app web-canary 1
app api 2
app db 1
app stuck 2 no
NS=backend app other 1

log "Certificates"
k -n shop apply -f - >/dev/null <<'EOF'
apiVersion: cert-manager.io/v1
kind: Certificate
metadata: { name: shop-tls }
spec:
  secretName: shop-tls
  dnsNames: [shop.example.test]
  issuerRef: { name: selfsigned, kind: ClusterIssuer }
---
apiVersion: cert-manager.io/v1
kind: Certificate
metadata: { name: edge-tls }
spec:
  secretName: edge-tls
  dnsNames: ["*.example.test"]
  issuerRef: { name: selfsigned, kind: ClusterIssuer }
EOF
# A certificate that expires in 5 days and only covers one of the Ingress's hosts.
tmp="$(mktemp -d)"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 5 \
  -subj "/CN=soon.example.test" -addext "subjectAltName=DNS:soon.example.test" \
  -keyout "$tmp/key.pem" -out "$tmp/crt.pem" 2>/dev/null
k -n shop create secret tls soon-tls --cert="$tmp/crt.pem" --key="$tmp/key.pem" \
  --dry-run=client -o yaml | k apply -f - >/dev/null
rm -rf "$tmp"

log "Ingresses"
k -n shop apply -f - >/dev/null <<'EOF'
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata: { name: web }
spec:
  ingressClassName: nginx
  tls: [{ hosts: [shop.example.test], secretName: shop-tls }]
  rules:
    - host: shop.example.test
      http:
        paths:
          - { path: /, pathType: Prefix, backend: { service: { name: web, port: { number: 80 } } } }
          - { path: /api, pathType: Prefix, backend: { service: { name: api, port: { name: http } } } }
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata: { name: broken }
spec:
  ingressClassName: nginx
  rules:
    - host: broken.example.test
      http:
        paths:
          - { path: /stuck, pathType: Prefix, backend: { service: { name: stuck, port: { number: 80 } } } }
          - { path: /gone, pathType: Prefix, backend: { service: { name: does-not-exist, port: { number: 80 } } } }
          - { path: /port, pathType: Prefix, backend: { service: { name: web, port: { number: 9999 } } } }
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata: { name: soon }
spec:
  ingressClassName: nginx
  tls: [{ hosts: [soon.example.test, other.example.test], secretName: soon-tls }]
  rules:
    - host: soon.example.test
      http:
        paths:
          - { path: /, pathType: Prefix, backend: { service: { name: web, port: { number: 80 } } } }
    - host: other.example.test
      http:
        paths:
          - { path: /, pathType: Prefix, backend: { service: { name: api, port: { number: 80 } } } }
EOF

k -n shop apply -f - >/dev/null <<'EOF'
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata: { name: via-traefik }
spec:
  ingressClassName: traefik
  rules:
    - host: traefik.example.test
      http:
        paths:
          - { path: /, pathType: Prefix, backend: { service: { name: web, port: { number: 80 } } } }
EOF

log "Gateway and routes"
k apply -f - >/dev/null <<'EOF'
apiVersion: gateway.envoyproxy.io/v1alpha1
kind: EnvoyProxy
metadata: { name: kind, namespace: envoy-gateway-system }
spec:
  provider:
    type: Kubernetes
    kubernetes:
      envoyService: { type: ClusterIP }
---
apiVersion: gateway.networking.k8s.io/v1
kind: GatewayClass
metadata: { name: eg }
spec:
  controllerName: gateway.envoyproxy.io/gatewayclass-controller
  parametersRef: { group: gateway.envoyproxy.io, kind: EnvoyProxy, name: kind, namespace: envoy-gateway-system }
---
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata: { name: edge, namespace: shop }
spec:
  gatewayClassName: eg
  listeners:
    - { name: http, protocol: HTTP, port: 80, allowedRoutes: { namespaces: { from: Same } } }
    - name: https
      protocol: HTTPS
      port: 443
      hostname: "*.example.test"
      tls: { mode: Terminate, certificateRefs: [{ name: edge-tls }] }
      allowedRoutes: { namespaces: { from: Same } }
    - { name: tcp, protocol: TCP, port: 9000, allowedRoutes: { namespaces: { from: Same }, kinds: [{ kind: TCPRoute }] } }
---
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata: { name: web, namespace: shop }
spec:
  parentRefs: [{ name: edge }]
  hostnames: [gw.example.test]
  rules:
    - matches: [{ path: { type: PathPrefix, value: / } }]
      backendRefs:
        - { name: web, port: 80, weight: 90 }
        - { name: web-canary, port: 80, weight: 10 }
---
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata: { name: cross, namespace: shop }
spec:
  parentRefs: [{ name: edge, sectionName: http }]
  hostnames: [cross.example.test]
  rules:
    - backendRefs: [{ name: other, namespace: backend, port: 80 }]
---
apiVersion: gateway.networking.k8s.io/v1
kind: GRPCRoute
metadata: { name: grpc, namespace: shop }
spec:
  parentRefs: [{ name: edge, sectionName: https }]
  hostnames: [grpc.example.test]
  rules:
    - matches: [{ method: { service: shop.Checkout, method: Pay } }]
      backendRefs: [{ name: api, port: 80 }]
---
apiVersion: gateway.networking.k8s.io/v1alpha2
kind: TCPRoute
metadata: { name: tcp, namespace: shop }
spec:
  parentRefs: [{ name: edge, sectionName: tcp }]
  rules:
    - backendRefs: [{ name: db, port: 80 }]
EOF

log "Metrics: Envoy Gateway proxies are scraped too"
k apply -f - >/dev/null <<'EOF'
apiVersion: monitoring.coreos.com/v1
kind: PodMonitor
metadata: { name: envoy-proxies, namespace: envoy-gateway-system }
spec:
  namespaceSelector: { matchNames: [envoy-gateway-system] }
  selector: { matchLabels: { app.kubernetes.io/name: envoy } }
  podMetricsEndpoints:
    - { port: metrics, path: /stats/prometheus }
EOF

log "Load generator"
k -n shop wait --for=condition=Programmed gateway/edge --timeout=120s >/dev/null || true
GATEWAY_SVC="$(k -n envoy-gateway-system get svc -l gateway.envoyproxy.io/owning-gateway-name=edge -o jsonpath='{.items[0].metadata.name}')"
k -n shop apply -f - >/dev/null <<EOF
apiVersion: apps/v1
kind: Deployment
metadata: { name: loadgen }
spec:
  replicas: 1
  selector: { matchLabels: { app: loadgen } }
  template:
    metadata: { labels: { app: loadgen } }
    spec:
      containers:
        - name: curl
          image: curlimages/curl:latest
          command: ["sh", "-c"]
          args:
            - |
              while true; do
                curl -s -o /dev/null -H 'Host: shop.example.test' http://ingress-nginx-controller.ingress-nginx.svc/
                curl -s -o /dev/null -H 'Host: shop.example.test' http://ingress-nginx-controller.ingress-nginx.svc/api
                curl -s -o /dev/null -H 'Host: broken.example.test' http://ingress-nginx-controller.ingress-nginx.svc/stuck
                curl -s -o /dev/null -H 'Host: broken.example.test' http://ingress-nginx-controller.ingress-nginx.svc/gone
                curl -s -o /dev/null -H 'Host: traefik.example.test' http://traefik.traefik.svc/
                curl -s -o /dev/null -H 'Host: gw.example.test' http://$GATEWAY_SVC.envoy-gateway-system.svc/
                sleep 0.2
              done
EOF

log "Waiting for the apps"
for d in web web-canary api db; do k -n shop rollout status "deployment/$d" --timeout=180s >/dev/null; done

# OpenShift Routes (the CRD only; kind has no router, so the status that a router would write is
# patched in here): a canary split with a Secret certificate, one the router refused, and one with
# a certificate inline that is about to expire (its key is thrown away).
log "Applying OpenShift Routes"
INLINE_DIR="$(mktemp -d)"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 5 \
  -keyout /dev/null -out "$INLINE_DIR/tls.crt" -subj "/CN=inline.apps.example.test" \
  -addext "subjectAltName=DNS:inline.apps.example.test" 2>/dev/null
k -n shop apply -f - >/dev/null <<ROUTES
apiVersion: route.openshift.io/v1
kind: Route
metadata: { name: os-web }
spec:
  host: os.apps.example.test
  path: /
  to: { kind: Service, name: web, weight: 80 }
  alternateBackends: [{ kind: Service, name: web-canary, weight: 20 }]
  port: { targetPort: 80 }
  tls: { termination: edge, externalCertificate: { name: shop-tls } }
---
apiVersion: route.openshift.io/v1
kind: Route
metadata: { name: os-taken }
spec:
  host: taken.apps.example.test
  to: { kind: Service, name: api }
---
apiVersion: route.openshift.io/v1
kind: Route
metadata: { name: os-inline }
spec:
  host: inline.apps.example.test
  to: { kind: Service, name: api }
  port: { targetPort: nope }
  tls:
    termination: edge
    certificate: |
$(sed 's/^/      /' "$INLINE_DIR/tls.crt")
ROUTES
rm -rf "$INLINE_DIR"
admit() { # route host [True|False] [message]
  local status="${3:-True}" message="${4:-}"
  k -n shop patch route "$1" --subresource=status --type=merge -p "{\"status\":{\"ingress\":[{\"host\":\"$2\",\"routerName\":\"default\",\"conditions\":[{\"type\":\"Admitted\",\"status\":\"$status\",\"reason\":\"HostAlreadyClaimed\",\"message\":\"$message\"}]}]}}" >/dev/null
}
admit os-web os.apps.example.test
admit os-inline inline.apps.example.test
admit os-taken taken.apps.example.test False "route shop/other already exposes taken.apps.example.test"

# NetworkPolicies, for the Policies view. kindnet (kind's default CNI) doesn't enforce them, so
# traffic keeps flowing; the graph judges the objects: api only takes ingress-nginx (the GRPCRoute
# through Envoy is blocked), web-canary is default-deny, db only lists a CIDR (unsure).
log "Applying the network policies"
k -n shop apply -f - >/dev/null <<'POLICIES'
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: { name: api-from-nginx }
spec:
  podSelector: { matchLabels: { app: api } }
  policyTypes: [Ingress]
  ingress:
    - from: [{ namespaceSelector: { matchLabels: { kubernetes.io/metadata.name: ingress-nginx } } }]
      ports: [{ port: 80 }]
---
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: { name: canary-default-deny }
spec:
  podSelector: { matchLabels: { app: web-canary } }
  policyTypes: [Ingress]
---
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: { name: db-from-cidr }
spec:
  podSelector: { matchLabels: { app: db } }
  policyTypes: [Ingress]
  ingress:
    - from: [{ ipBlock: { cidr: 10.0.0.0/8 } }]
POLICIES

cat <<EOF

Done. Context: $CONTEXT
  Open Kubyl, pick the context, and open "Route flow" under the cluster (or the Route flow
  action on an Ingress, Gateway, route or Service).

  Try also: add the grant that makes shop/cross work
    kubectl --context $CONTEXT -n backend apply -f - <<'GRANT'
    apiVersion: gateway.networking.k8s.io/v1beta1
    kind: ReferenceGrant
    metadata: { name: from-shop }
    spec:
      from: [{ group: gateway.networking.k8s.io, kind: HTTPRoute, namespace: shop }]
      to: [{ group: "", kind: Service }]
    GRANT
EOF
