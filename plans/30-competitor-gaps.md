# Phase 30: Close the gaps to Lens, k9s, Kubeli and Kubernetic

**Status:** plan, nothing built (2026-12-19)
**Depends on:** 02 (tables, details), 05 (terminal), 11 (kubeconfig), 22 (Helm), 24 (resource views), 29 (route flow)
**Owns:** small commits in the crates named per task; no new crate planned (the create wizard may become `kubyl_create`, `kubyl_create_core`).

## Goal

The website compares Kubyl with Lens, k9s, Kubeli and Kubernetic (`kubyl-website/src/lib/compare/*.ts`,
facts read 2026-10-14 and 2026-12-14). Every row where Kubyl says "no" or "partly", every sentence of
the "short version", and what a switcher from each tool names as missing is a gap. This phase lists
them, drops what Kubyl does not want to be, and orders the rest. Result: a person leaving one of the
four tools finds what they used daily.

Scope is the **desktop app**. Rules as in every phase: logic in GPUI-free `*_core` crates, no
blocking work on the UI thread, no GPL dependencies, no secrets in logs or settings.

## Findings first

1. **The website is behind the app.** `compare/k9s.ts` (FAQ "Does Kubyl have the xray view? Not yet"),
   `docs/reference.ts:437` and the k9s summary say there is no xray; `kubyl_xray` and Pulses landed in
   PR #56 (`ff85ccd`). Fix the pages before counting this as a gap (task 0).
2. **Unverified.** Set image, rollout pause/resume and a jump-to-owner key were not found in a grep of
   `crates/*/src`; task 1 confirms each before anyone builds.

## Gap inventory

From the four pages (what Kubyl lacks or only partly has) and the competitors' own rows:

| # | Gap | Who has it | Decision |
|---|-----|-----------|----------|
| 1 | **Set image** on a workload container, **pause/resume rollout** | Lens, Kubernetic, Kubeli | build |
| 2 | **Create resources**: templates for common kinds, then guided forms (Deployment, Service, ConfigMap, Ingress, CronJob, Secret) | Kubernetic | build, templates first |
| 3 | **Jump to owner** key (`Shift-J` in the k9s preset) | k9s | build, small |
| 4 | **Resource diagram**: namespace to workload to pod, interactive | Kubeli | build on `kubyl_xray_core` and the route-flow graph widgets |
| 5 | **Interface languages** (German, Simplified Chinese) | Kubeli | decide: message catalog first, German as pilot |
| 6 | **k9s config import**: aliases, hotkeys, plugins (k9s files are not read) | k9s | build aliases and hotkeys import; plugins see 7 |
| 7 | **Custom actions / plugins**: run a command on a selected row with variables (k9s plugins, Lens extensions in spirit) | k9s, Lens | build as settings-defined actions, no extension API |
| 8 | **Benchmark runner** for services (k9s `hey`) | k9s | skip: out of scope, say so on the page |
| 9 | **Skins** | k9s | skip: Graphite and Paper only (design system, phase 27) |
| 10 | **Tekton** Tasks and Pipelines | Kubernetic (Team) | decide: only on demand |
| 11 | **Port-forward tray menu** | Kubeli (macOS) | decide: small, after the platform shell work |
| 12 | **More agents out of the box** (OpenCode, Droid, others over ACP) | Kubeli | check they work over ACP, document, add presets |
| 13 | **Browser UI / team edition with SSO** | Lens (Pro), Kubernetic (Team) | not in this repo; the page already says it is coming |
| 14 | **Extensions, Hotbar, Lens catalog, commercial support, AI cost optimization** | Lens | skip, named under "What doesn't carry over" |
| 15 | **Helm bundled** (no CLI needed) | Kubernetic | decide: keep the `helm` CLI; make the missing-CLI state say how to install |
| 16 | **Terminal/SSH use** | k9s | skip, by design |

Where Kubyl is already ahead (no work): Argo CD, Flux, Security Center, cost, cloud discovery, MCP,
alerts, network flows, Prometheus, file browser, kubeconfig editor, production mode, a cluster per
tab, command palette, k9s keymap, routes as a flow graph.

## Tasks

### 0. Make the four pages true (do first, 1 hour)
- [ ] `compare/k9s.ts`: xray and Pulses move from "not yet" to "yes"; FAQ and summary; `docs/reference.ts`
- [ ] Re-read all four competitors, bump `verifiedOn`, check each "no" row once more (Lens 14 Oct is the oldest)

### 1. Set image, pause and resume rollout
- [ ] Confirm in code that neither exists (`kubyl_resources_core` actions, `kubyl_explorer` details)
- [ ] `set image` action on Deployment, StatefulSet, DaemonSet, CronJob: container picker, new image, diff, apply through the existing server-side apply path; production asks for the name as for every change
- [ ] `pause` and `resume` on Deployments (`spec.paused`), badge when paused (health already knows `paused`)
- [ ] Palette actions, k9s keymap unchanged; live test on kind

### 2. Create resources
- [ ] Palette `Create: …` and a sidebar "New" button open the YAML editor with a template (Deployment, StatefulSet, DaemonSet, Job, CronJob, Service, Ingress, ConfigMap, PVC, Namespace, ServiceAccount, Role/Binding); dry run and diff before apply exist already (phase 11)
- [ ] Secret: a key/value form only, values never in logs, state or the agent prompt
- [ ] Guided forms (fields to YAML) for Deployment, Service, Ingress, ConfigMap; one form definition per kind in a `*_core` crate, round trip tested against the schema validator
- [ ] Context-aware: "Create Service for this Deployment", "Expose", "Create Ingress for this Service"

### 3. Jump to owner
- [ ] Action and key (`Shift-J` in the k9s preset, `Go to Owner` in the palette); on multiple owners a picker; keymap docs and the k9s page row become "yes"

### 4. Resource diagram
- [ ] Mockup first (both themes): namespace, workload, ReplicaSet, pod, plus Services and Ingress/Routes lanes
- [ ] Core: a graph from objects the explorer caches (reuse `kubyl_xray_core::build` and the routeflow graph model, no new cluster reads)
- [ ] View with pan, zoom, health colours, click to open details, namespace and kind filters; stays smooth at 2,000 nodes (cluster with many pods: collapse to ReplicaSet counts)

### 5. Languages (decision, then pilot)
- [ ] Decide: catalog format (Fluent or gettext-style), how GPUI strings are looked up, who translates; no string concatenation for sentences
- [ ] Extract strings of one view as a spike; if it costs more than 2 days, defer
- [ ] German pilot; setting `ui.language`; English stays the fallback for every missing key

### 6. k9s migration
- [ ] Import `aliases.yaml` (aliases to palette commands) and `hotkeys.yaml` (key to command) from `~/.config/k9s` on request: `App: Import k9s Configuration…`; shows what maps and what does not
- [ ] Skins, `config.yaml` and plugins are reported as not imported

### 7. Custom actions
- [ ] Settings-defined actions per kind: name, command, arguments with `$NAME`, `$NAMESPACE`, `$CONTEXT`, `$KUBECONFIG`, shown in the row menu and palette
- [ ] Runs in a terminal tab (phase 05) with the cluster's context; confirm dialog on production; never expands Secret data; documented in `docs/`
- [ ] No extension API, no in-process plugins

### 8. Smaller decisions
- [ ] 10 Tekton: wait for a request; if built, read-only views of PipelineRuns and TaskRuns first
- [ ] 11 Tray menu: after the shell has a tray at all
- [ ] 12 Agents: run OpenCode and Droid over ACP once, record the result in `docs/agents`, add presets
- [ ] 15 Helm: first-run state for a missing `helm` with the install command per OS

### 9. Website follow-up (every task)
- [ ] When a row turns "yes", change it in `kubyl-website/src/lib/compare/*.ts` and in the docs in the same release, bump `verifiedOn`. Rows that stay "no" on purpose (8, 9, 14, 16) get a sentence why.

## Order

0, then 1 and 3 (small, daily use), 6 and 7 (they decide whether k9s users stay), 2 (the biggest
Kubernetic gap), 4, then 5 as a decision. 8 as requests come.

## Definition of done

The global definition of done in `plans/README.md`; a live check on kind per feature; the matching
compare-page row updated; for UI work a mockup and a look in the running app.

## Open questions

1. Languages: worth the maintenance for a one-person project, or later?
2. Custom actions (7): is "run a command with variables" enough, or do you want a real plugin story?
3. Tekton: skip until someone asks?
