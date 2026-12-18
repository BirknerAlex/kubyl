# Phase 28: More agent tools (HTTP through port-forwards, settings, diagnosing and fixing clusters)

**Status:** done (branch `phase/28-agent-tools`)
**Depends on:** 26 (MCP tools, change gate, approvals); `kubyl_portforward_core` (ephemeral forwards)
**Owns:** `kubyl_mcp_core` (new tools, one module per area); small commits in `kubyl_portforward_core` (open a forward for any target), `kubyl_mcp` and `kubyl_agent_core` (approval cards), `kubyl_settings_core` (agent-writable flag), `kubyl_helm_core`, `kubyl_flux_core`, `kubyl_argocd_core`, `kubyl_xray_core`, `kubyl_terminal_core` (their data for the tools; `helm_core` and `flux_core` already have an `agent.rs`)

## Goal

Today's tools read objects and make five kinds of change. Agents (threads and outside MCP clients) get more, all behind the phase 26 gates:

1. **Network:** `http_request` to anything a port-forward reaches, and `list_ports`.
2. **Settings:** `get_settings`, `set_setting` for an allowlisted part of settings.json.
3. **Diagnosing:** bundles that answer "why isn't this running?" in one call.
4. **Fixing:** the usual reversible fixes as their own tools (the card says what they do), Helm and GitOps, and a shell in a Pod.

## Rules (all tools)

- Read tools run without approval. Change tools are listed always and refuse while the writes switch is off (agents cache the tool list), on read-only clusters, and for Secrets.
- Every change is a proposal the user approves (Apply/Reject card in the thread, a dialog for outside clients). **No typed cluster name on production clusters, for the new tools and for phase 26's** (`apply_manifest`, `patch_resource`, `delete_resource`, `scale_resource`, `restart_resource`; decided): the typed name suits a dialog, not an AI chat. Writes switched on plus a normal Apply/Reject is enough.
- Output goes through `tools::finish` (token shapes scrubbed, size cap `agent.max_tool_output_kib`). Nothing Secret passes through the agent; responses and logs are untrusted text and the tool descriptions say so.
- Dedicated tools refuse what they shouldn't do and say why in a readable message (e.g. `delete_pod` on a Pod without a controller).
- No protocol change for `kubyl.v1` clients; this is the desktop MCP surface only.
- **All logic lives in GPUI-free `*_core` crates**, like the other phases. Tools, gates, request building, diagnosis bundles, diffs, limits and masking go in `kubyl_mcp_core` (tool modules) and the domain `*_core` crates (`kubyl_portforward_core`, `kubyl_helm_core`, `kubyl_flux_core`, `kubyl_argocd_core`, `kubyl_xray_core`, `kubyl_terminal_core`, `kubyl_settings_core`); none of them may depend on `gpui`. `kubyl_mcp` and `kubyl_agent` only render: the approval card and dialog take a ready `Proposal` (summary, warnings, masked or unmasked diff, request text) and return a `Decision`. Cards are built as data in the core (a `Proposal` kind per tool family), so every tool is testable on `TestHost`/fakes without a window.

## Network: `http_request`, `list_ports`

- **One tool, the forward is an implementation detail.** `http_request` opens a temporary forward (`Target::ephemeral`, never saved, not in the forwards list), sends the request and drops the forward when done.
- **Targets:** `kind` (`pod`, `service`, `deployment`, `statefulset`, `daemonset`, …), `name`, `namespace`, `port` (number or name). Services and workloads resolve to a Pod like the UI (`resolve.rs`). Not reachable, by design: arbitrary IPs and hosts, ExternalName Services, Services without a ready Pod.
- **Methods:**
  - `GET`, `OPTIONS` (and `HEAD`): read tools, no approval, also on read-only clusters.
  - Every other method (`POST`, `PUT`, `PATCH`, `DELETE`, …) needs the writes switch on *and* the user's approval of that request; refused on read-only clusters.
  - The gate works on the method and doesn't judge endpoints. A `GET` that changes state (e.g. Prometheus `/-/reload`) is a defect of the target, not of Kubyl (decided).
- **Approval card** shows method, full URL (cluster, target, port, path, query), headers and body **unmasked**; the response goes back masked.
- **Output:** status line, selected response headers, body as text; binary bodies summarised (type, size). Limits: 8 MiB read, 256 KiB request, 30 s; the answer comes in pages of the tool-output limit (`offset`), and `grep` keeps only matching lines; `duplicates` (series occurring twice), `count_by` (a ranked count per regex match), `head` and `tail` answer questions about the whole body without paging.
- **TLS:** `scheme` argument (`http`/`https`), default from `resolve::http_kind`. Certificates are **never verified** (decided): the connection runs through the API server's authenticated port-forward to a workload inside the cluster, where certificates are self-signed or private and rarely match `127.0.0.1` or a Pod IP.
- **Pods vs Services:** a Pod forward bypasses the Service and reaches admin and debug ports (pprof, Envoy admin, JMX). That's intended; reads are free, everything else is approved.

## Settings: `get_settings`, `set_setting`

- `SettingsStore::set_value` and the catalog exist; the store lives on the main thread, so the tools talk to it over a command channel (like `Reach`).
- **Allowlist** (a per-item flag in the catalog), not a denylist, so new settings are agent-safe by default. Never writable: `mcp.*`, `agent.*`, anything that selects kubeconfigs, credentials or commands. `get_settings` reads only allowlisted items.
- Every `set_setting` is an approval card with old and new value.

## Diagnosing (read tools)

- `diagnose_pod`: phase, container states and last termination (reason, exit code, OOM), restarts, probe failures, scheduling and image-pull events, `logs --previous` tail, owner.
- `related_resources`: owner chain, Service → EndpointSlices → Pods, Ingress/Route → Service, PVC → PV, Pod → node (read directly from the API; `kubyl_xray_core` builds trees from loaded lists, which these calls don't have).
- `rollout_status`, `rollout_history`: progress, stuck reasons (`ProgressDeadlineExceeded`, unavailable replicas), revisions with image and change cause.
- `node_status`: conditions, pressure, taints, allocatable vs requested, the Pods on the node.
- `helm_list`, `helm_history`, `helm_values`, `helm_diff` (current vs a revision or a values change). Release storage Secrets stay refused; values are masked.
- `gitops_status`: Flux and Argo CD sync and health with the failing condition.

## Fixing (change tools)

- `rollback_resource`: undo a rollout to a revision (Deployment, StatefulSet, DaemonSet); the card shows the diff.
- `cordon_node`, `uncordon_node`.
- `drain_node`: evictions respecting PDBs; the card lists the Pods affected and PDB blockers; no forcing of Pods without controllers unless the card says so.
- `delete_pod` / `evict_pod`: refuse bare Pods (no controller) with a message.
- `trigger_cronjob`, `suspend_cronjob` (and resume).
- `helm_rollback`, `helm_upgrade`: the card shows the revision or values diff.
- `reconcile` (Flux), `sync` (Argo CD): the annotation or operation request Kubyl's own buttons use.
- `dns_check`, `connectivity_check`: from inside the cluster (exec or a short-lived debug Pod; change-gated because it creates something).
- `exec_in_pod`: arbitrary code in a workload, the most powerful tool here. The card shows cluster, Pod, container and the exact command line (`["sh","-c",…]` shown as such). Warnings for commands that read the service-account token, mounted Secrets, credential files or the environment (patterns in `kubyl_mcp_core::exec`; `kubyl_agent_core::policy` is about local commands and depends on this crate). Time limit, output cap, no TTY, no stdin; refused on read-only clusters; env dumps masked like env vars in `get_resource`. Pods without a shell: first check whether the first version is enough. If not, reuse the debug machinery of the terminal (`kubyl_terminal_core::exec`, ephemeral debug containers; `terminal.debug_image`, default `busybox`) and the maintained debugging image Kubyl's node shell uses (`terminal.node_shell_image`, default `docker.io/tyrola/kubyl-debug`), with the same card and gates as `exec_in_pod`.

## Order and tasks

1. [x] `Reach::reach_target(ReachTarget)` (ephemeral, any `ForwardKind`) next to `ReachRequest`, with a fake; a `Send` reach handle in `ToolContext`, filled in by the hub and the thread
2. [x] `list_ports`, `http_request` for `GET`/`OPTIONS`/`HEAD` with limits, no certificate checks, masked output
3. [x] `http_request` write methods: gate, `Proposal` kind for requests, card, dialog for outside clients
4. [x] Diagnosing bundle: `diagnose_pod`, `related_resources`, `rollout_status`/`rollout_history`, `node_status`
5. [x] Small fixes: `rollback_resource`, `cordon_node`/`uncordon_node`, `delete_pod`/`evict_pod`, `trigger_cronjob`/`suspend_cronjob`
6. [x] Helm and GitOps: read tools, then `helm_rollback`/`helm_upgrade`, `reconcile`/`sync`
7. [x] Settings channel, allowlist flag in the catalog, `get_settings`, `set_setting`
8. [x] `drain_node`
9. [x] `exec_in_pod`, then `dns_check`/`connectivity_check`
10. [x] Tests per tool in the existing style: handler gating (off, read-only cluster, Secrets, GET vs POST), card contents, approved/rejected send once/never (fake API server as in `kubyl_mcp_core/tests/changes.rs`, a fake HTTP server behind `Reached::fake`), masking, the allowlist refusing `mcp.*`
11. [x] Live tests against `kubyl-dev` (kind): a Pod admin port, a crashing Pod, a stuck rollout, a drain with a PDB, Helm and Flux releases
12. [x] Remove the typed PROD confirmation from phase 26's change tools (`kubyl_mcp::view::ask`, thread card, outside-client dialog) and its tests
13. [x] README: update the rows (incl. the phase 26 rows, which mention the typed confirmation) "Agent access to the cluster" and "Agent changes" with the new tool lists

## Open questions

None. Decided: `set_setting` is covered by "Allow changes" (with an approval card per change); phase 26's change tools drop the typed PROD confirmation; debug containers wait for the first `exec_in_pod`, then reuse the terminal's debug image.

## Handoff log

**2026-12-18, done.** One commit per step on `phase/28-agent-tools`; the live test passes twice in a row on a kind cluster with Flux and Argo CD.

- **Where things are:** `kubyl_mcp_core::{net, inspect, fixes, helm, gitops, exec, appsettings}`; each has `definitions()` and a `call`/`check` that `tools.rs` and `changes.rs` dispatch to. A change tool returns a `Checked` (a `Proposal` and an `Action`); anything that isn't a patch, delete or scale is an `Action::Run(Job)`, a closure that runs after the approval. `ToolContext` got `reach`, `helm`, `debug_image` and `settings`, filled by `kubyl_mcp::context` (`kubyl_mcp::context::serve_settings` answers settings requests on the main thread).
- **Changed on the way:** certificates of `http_request` aren't verified at all (decided; there is no `insecure_tls`); the typed PROD confirmation is gone from the thread card and from the outside-client dialog (`kubyl_mcp::view::ask`); the agent panel knows every tool from the definitions (`KUBYL_TOOLS`), so a new tool needs no list; `set_setting` skips the read-only check of the cluster (a setting is Kubyl's).
- **Found by the live test:** kube's `evict` names the delete options `delete_options`, which the API server ignores, so the eviction is posted by hand with the Pod's UID; the client retries a 429 (a budget) with a backoff, so an eviction gives up after 20 s with a message; Pods that an eviction leaves `Succeeded` still match a Service's selector (`related_resources` shows them as `Completed`).
- **Not done:** ephemeral debug containers for Pods without a shell (build on the first `exec_in_pod`; reuse `kubyl_terminal_core::exec` and the debug image if needed); `helm_upgrade` takes `repo/name` or `oci://…` only (no repository URL); the outside MCP server's settings tools need a connected cluster to be picked.
- **Tests:** unit tests in each module, integration tests per area in `kubyl_mcp_core/tests` (a fake API server with WebSocket exec, a fake workload, a fake `helm`), a GPUI test of the settings channel, and `tests/live.rs` (ignored; `script/agent-tools-dev.sh`).
