#!/usr/bin/env bash
# Sample workloads for the agent tools (`kubyl_mcp_core/tests/live.rs`), in the namespace
# `agenttest` of the kind cluster from script/dev-cluster.sh:
#   - Deployment `web` (nginx, a Service, a PodDisruptionBudget; `--revisions` makes revision 2),
#   - Pod `admin-demo` (busybox httpd on 9090: an "admin" port without a Service),
#   - Deployment `crashy` (exits with code 3: CrashLoopBackOff), CronJob `report`,
#   - the Helm release `demo` (2 revisions, a credential-like value) from a chart repository
#     `local` served on 127.0.0.1:8099 (in $KUBYL_DEV_DIR/helm; the helm config stays there too).
#
# Usage:
#   script/agent-tools-dev.sh            create or update everything
#   script/agent-tools-dev.sh --delete   remove the namespace, the release and the repository server
#
# Then run the live test (prints every tool's answer):
#   eval "$(script/agent-tools-dev.sh --env)"
#   cargo test -p kubyl_mcp_core --test live -- --ignored --nocapture --test-threads=1
#
# Needs: kubectl, helm, python3 and the cluster (script/dev-cluster.sh; two workers make the
# drain more interesting). Respects $KUBECONFIG and $KUBYL_DEV_CLUSTER.
set -euo pipefail

CLUSTER="${KUBYL_DEV_CLUSTER:-kubyl-dev}"
CONTEXT="kind-${CLUSTER}"
DIR="${KUBYL_DEV_DIR:-/tmp/kubyl-dev}"
PORT=8099
export HELM_REPOSITORY_CONFIG="$DIR/helm/repositories.yaml" HELM_REPOSITORY_CACHE="$DIR/helm/cache" HELM_CONFIG_HOME="$DIR/helm/config"

log() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }
k() { kubectl --context "$CONTEXT" "$@"; }

if [ "${1:-}" = "--env" ]; then
  # One file for the test even when KUBECONFIG lists several (it holds this context's
  # credentials, in a development directory). A new file: the source may be this very path.
  mkdir -p "$DIR"
  kubeconfig="$(mktemp "$DIR/kubeconfig.XXXXXX")"
  chmod 600 "$kubeconfig"
  kubectl config view --raw --flatten --minify --context "$CONTEXT" >"$kubeconfig" || { rm -f "$kubeconfig"; die "couldn't read the kubeconfig for $CONTEXT"; }
  printf 'export HELM_REPOSITORY_CONFIG=%q HELM_REPOSITORY_CACHE=%q HELM_CONFIG_HOME=%q\n' "$HELM_REPOSITORY_CONFIG" "$HELM_REPOSITORY_CACHE" "$HELM_CONFIG_HOME"
  printf 'export KUBYL_TEST_KUBECONFIG=%q KUBYL_TEST_CONTEXT=%q KUBYL_TEST_CHART=local/demo\n' "$kubeconfig" "$CONTEXT"
  exit 0
fi

for tool in kubectl helm python3; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is not installed"
done
k get nodes >/dev/null 2>&1 || die "the context $CONTEXT isn't reachable (script/dev-cluster.sh creates the cluster)"

stop_server() { pkill -f "http.server $PORT --bind 127.0.0.1" 2>/dev/null || true; }

if [ "${1:-}" = "--delete" ]; then
  log "Removing the sample workloads"
  helm --kube-context "$CONTEXT" uninstall demo -n agenttest >/dev/null 2>&1 || true
  k delete namespace agenttest --ignore-not-found
  stop_server
  rm -rf "$DIR/helm" "$DIR/chart"
  exit 0
fi

log "Creating the workloads in agenttest"
k get namespace agenttest >/dev/null 2>&1 || k create namespace agenttest >/dev/null
# A Pod's command can't be updated: start it fresh.
k -n agenttest delete pod admin-demo --ignore-not-found >/dev/null
k -n agenttest apply -f - >/dev/null <<'YAML'
apiVersion: apps/v1
kind: Deployment
metadata: {name: web}
spec:
  replicas: 2
  selector: {matchLabels: {app: web}}
  template:
    metadata: {labels: {app: web}}
    spec:
      containers:
        - name: web
          image: nginx:1.27-alpine
          ports: [{name: http, containerPort: 80}]
          env:
            - {name: DB_PASSWORD, value: hunter2}
            - {name: REGION, value: eu}
---
apiVersion: v1
kind: Service
metadata: {name: web}
spec:
  selector: {app: web}
  ports: [{name: http, port: 80, targetPort: http}]
---
apiVersion: policy/v1
kind: PodDisruptionBudget
metadata: {name: web-pdb}
spec:
  minAvailable: 1
  selector: {matchLabels: {app: web}}
---
apiVersion: v1
kind: Pod
metadata: {name: admin-demo, labels: {app: admin-demo}}
spec:
  containers:
    - name: httpd
      image: busybox:1.37
      command: ["sh","-c","mkdir -p /www && echo '{\"status\":\"ok\"}' > /www/health && httpd -f -p 9090 -h /www"]
      ports: [{name: admin, containerPort: 9090}]
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: crashy}
spec:
  replicas: 1
  selector: {matchLabels: {app: crashy}}
  template:
    metadata: {labels: {app: crashy}}
    spec:
      containers:
        - name: crashy
          image: busybox:1.37
          command: ["sh","-c","echo 'fatal: cannot open config' >&2; exit 3"]
---
apiVersion: batch/v1
kind: CronJob
metadata: {name: report}
spec:
  schedule: "*/30 * * * *"
  jobTemplate:
    spec:
      template:
        spec:
          restartPolicy: Never
          containers:
            - {name: r, image: busybox:1.37, command: ["sh","-c","echo report done"]}
YAML
k -n agenttest rollout status deploy/web --timeout=180s >/dev/null

# Revision 2 of `web`, once.
if [ "$(k -n agenttest get rs -l app=web -o name | wc -l | tr -d ' ')" -lt 2 ]; then
  log "Making revision 2 of web"
  k -n agenttest set image deploy/web web=nginx:1.28-alpine >/dev/null
  k -n agenttest rollout status deploy/web --timeout=180s >/dev/null
fi

log "Creating the Helm release demo and the chart repository local"
mkdir -p "$DIR/helm/repo" "$DIR/helm/cache" "$DIR/helm/config" "$DIR/chart"
[ -d "$DIR/chart/demo" ] || helm create "$DIR/chart/demo" >/dev/null
helm package "$DIR/chart/demo" -d "$DIR/helm/repo" >/dev/null
helm repo index "$DIR/helm/repo" --url "http://127.0.0.1:$PORT"
stop_server
(cd "$DIR/helm/repo" && exec nohup python3 -m http.server "$PORT" --bind 127.0.0.1 >"$DIR/helm/http.log" 2>&1 </dev/null) &
sleep 1
helm repo add local "http://127.0.0.1:$PORT" --force-update >/dev/null
if ! helm --kube-context "$CONTEXT" status demo -n agenttest >/dev/null 2>&1; then
  helm --kube-context "$CONTEXT" install demo "$DIR/chart/demo" -n agenttest \
    --set service.type=ClusterIP --set image.tag=1.27-alpine >/dev/null
  helm --kube-context "$CONTEXT" upgrade demo "$DIR/chart/demo" -n agenttest \
    --set replicaCount=2 --set image.tag=1.27-alpine --set secretish.password=hunter2 >/dev/null
fi
helm --kube-context "$CONTEXT" -n agenttest history demo
log "Done. Run: eval \"\$(script/agent-tools-dev.sh --env)\" and the live test (see this script's header)."
