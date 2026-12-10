# Phase 27 reviews (2026-12-10)

Two reviews of the screenshots in `design/screenshots/01–11` against the mockups. 02, 06, 10 and
12 were mis-captured (Welcome, Flux `Alert` CRDs, palette): re-shoot those before re-reviewing.

## UI review: consistency and pixel craft

The views were restyled in parallel, so the same element exists in several variants, in the
screenshots and in code (local `widgets.rs` copies). Target: one `kubyl_ui` component each, the
local copies deleted.

| Element | Local copies today | Shared component |
|---|---|---|
| Button | kubyl_ui `Button` off-spec (26 h, r5, 13 px); local `button`/`small_button`/`row_button`/`text_button`… in logs, netflow, prometheus, alerts, explorer, updates, webview, dialogs | `Button` 28 h / r7 / 12.5 px / 500, `.small()`, `.selected()`, `.kbd()` |
| Segmented control | argocd, flux, helm (`segmented`/`segment`), kubeconfig `segmented<T>`, overview `range_segment`, netflow range, YAML, argocd `mode_button` | `Segmented<T>`: on = raised + shadow, never accent-soft |
| Filter chip | `filter_chip` argocd/flux/helm, `pill` alerts/logs, netflow `verdict_chips`, operators/helm `toggle_chip`, overview, palette | `FilterChip` + `ChipGroup`; tint = bucket has problems, fill = selected |
| Status pill | `tinted_pill`/`pill` argocd/flux/helm/operators, `sync_/health_/state_/severity_/verdict_pill`, kube `pill`/`badge` | `StatusPill` `.tone()` `.neutral()` `.dot()` |
| Tag | kubyl_ui `Chip`, alerts/prometheus `label_chip`, explorer `chips()` | `Tag::mono()`, r5 |
| View bar | `view_bar` argocd/flux/helm, explorer/alerts/kube/overview + ~15 `render_toolbar`s | `ViewBar` 36 pt: chips │ filter │ Live; counts move to the toolbar subtitle |
| Filter field | argocd/flux/helm copies, explorer (mono placeholder), logs, helm, netflow | `FilterField` with tokens and trailing toggles |
| Tabs in a pane | inspector pill tabs, helm underline, YAML bottom panel, palette scopes | `Tabs` underline, single row, overflow ⋯ |
| Card / section | `card()` argocd/flux/helm/netflow/updates/explorer/kubeconfig, kube cards, overview cards | `Section` (label outside) + `Card` r10 |
| Issue card | helm `issue_card`, kube `issue` | `IssueCard` |
| Key/value rows | `kv` in 11 crates + `kv_row`/`kv_text`/`kv_mono` | `KvList` + `KvValue::{Text, Mono, Link, Element}` |
| Toggle | argocd, kubeconfig, kube `toggle`, YAML toggles drawn as chips | `Switch`, `SwitchRow` |
| Key hints | `KeyHints` bar with accent letters | `Kbd` keycaps in the status bar, priority overflow, no accent |
| Live indicator | green pill (explorer/argocd/flux/alerts), netflow text, logs footer | `LiveIndicator` |
| Empty state | several ad-hoc layouts | `EmptyState` |

Pixel fixes:
- Inspector header: single-row underline tabs, 600 mono name, kind line, quick-action tiles.
- Owner chain overflows its card and wraps "›"; container name collides with its state.
- Logs footer text collides with Follow; the logs view bar wraps.
- Helm has a second, inline detail pane; dock tabs clip ("Act").
- Sidebar nav is cut by the switcher border (needs an inset and fade).
- No middle truncation for names; the last table column is clipped without an ellipsis.
- Mono placeholder in the Pods filter; uppercase "WEB VIEWS".
- Mixed section-label insets; radius values 3–13 instead of 7/10/12/14; mixed primary weights.

## UX review (product owner)

P0:
1. Land on the Overview when a cluster is connected. Show Welcome only without kubeconfigs.
2. Problems first: Pods sorts failing first, the status chips filter, group by owner. The same
   holds for pending Helm releases, dropped flows and the first error in logs.
3. One inspector: no second detail pane, no empty dock. A problem card and an action row come
   first.
4. Name the Flux `Alert` objects "Flux Alerts". Alertmanager gets an empty state when there is no
   source.
5. The production guard belongs to the cluster settings, not to a toggle in the editor. PROD stays
   visible in the header and the apply bar.

P1:
- Title and scope show three or four times: show each once.
- A resource tab changes the sidebar's scope.
- Key hints overflow, and destructive hints look like the others.
- The palette doesn't find "manage kubeconfigs" and ranks events above workloads.
- Sidebar: Favorites tutorial text, no problem badges, the switcher lacks env tags.
- "MCP failed" shows in red on every screen.
- YAML has duplicate toggles and a squeezed editor; Apply is primary when there are no changes.

## Round 2 (after the shared components)

Fixed since round 1:
- Overview landing, failing pods first, and the crash card at the top of the inspector.
- Prod guard: the editor override is gone.
- MCP status no longer shows red.
- Plan jargon removed from UI text; Flux alerts renamed.
- Sidebar highlights the active view.
- Buttons, segmented controls, filter chips, issue cards, toggles, keycaps and the live indicator are shared.

Open, in order:
1. One dropdown trigger. `kubyl_ui::MenuButton` gets `.dropdown_menu()` and replaces the ~38
   `gpui_component Button as MenuButton` aliases. The four namespace pickers become one `NamespaceMenu`.
2. One inspector: the Helm and Clusters inline detail panes move into the dock. The dock opens
   on Details for a selection and stays closed when there is nothing to show.
3. One view-bar structure: chips │ filter │ scope │ Live. Live and scope are `flex_none`.
   Pods gets status chips (All/Failing/Pending/Running/Completed) and group by owner. Counts go
   to the toolbar subtitle, so the title isn't shown 3–4×.
4. A `Tabs` component with "⋯" overflow, which fixes the inspector "Files" and dock "Act" clipping.
   - Palette scopes become underline tabs.
   - YAML keeps one of its two Edit/Diff/Problems controls.
   - The inspector tiles become actions only (Logs, Shell, Forward, ⋯), and the tabs become Overview, YAML, Events, Describe.
5. Truncation pass:
   - The last table column ellipsizes.
   - Placeholders ellipsize.
   - Names truncate in the middle in Argo, Network and Overview.
   - The "……" double ellipsis goes.
6. Section labels sit outside cards everywhere (Overview, Clusters). A padded `card()` replaces
   `section_card`, `form_card` and `parts::card`.
7. Status colour rule: `StatusPill::color` keeps good states quiet. Delete `parts::state`,
   `verdict_pill` and `activity_chip`.
8. `EmptyState` for the Alerts no-source state, the YAML diff, the dock "No warnings" and the inspector Usage.
9. Data and separators:
   - The banner and the Pods card must agree on pending.
   - No dangling "·" at line wraps.
   - Sentence case everywhere ("Helm releases").
10. Theme polish:
    - The light IssueCard message background.
    - Toggle off-state contrast.
    - A sidebar bottom fade above the switcher.
    - Palette selected-row meta contrast.
11. UX:
    - The crash card shows the previous container's last log lines, with "Previous logs" as primary.
    - Key hints overflow with "⋯", and destructive hints are red.
    - The sidebar scope doesn't follow YAML/logs tabs; red problem badges.
    - Helm pending releases and dropped flows come first; flows are grouped.
    - Applications moves into a GitOps/Platform group.
- 2026-12-10: Round-2 fixes landed (dropdown trigger, one inspector, pod chips, palette tabs, YAML
  control, overview/logs/alerts/netflow fixes, dock follows selection). Round-3 review recorded
  above; screenshots 01–10 retaken.

## Rounds 3 and 4 (after the round-2 and round-3 fixes)

Screens: `design/screenshots/01–12` (2026-12-10, round 4; 11 and 12 are Paper). `07-gitops` is
stale: the round-4 Argo CD shot landed on a Deployment page, not Applications; retake it.

Fixed in rounds 3–4: one dropdown look (`dropdown_button` / `dropdown_icon_button`, also the
sidebar and settings); Helm and Clusters details in the dock (`kubyl_core::Inspector`); a
selection switches the dock to Details; pod status chips, failing then pending first; metrics
columns hidden without metrics; inspector tiles Logs/Shell/More and tabs Overview/YAML/Events/
Describe; crash card stays while a container keeps failing; owner row names the Deployment;
Clusters dock pins its buttons; Helm details one primary + More; palette underline tabs and
status/age preview; one YAML mode control, Apply default; key hints fade at the edge, destructive
ones red; toggles use the accent; tiles capped at 88 px; netflow groups identical flows and keeps
red on the verdict; Overview stat cards equal height, banner and Pods card agree; light theme in
the screenshot harness again; section labels outside cards; quiet good states in tables.

Open after round 4, in order:

1. **Data:** palette preview shows a Deployment "0/0 ready" (use spec.replicas / readyReplicas).
2. **Pending pods:** no cause card in the inspector (IssueCard with the scheduler message); Logs
   of a pod that never started shows "No log lines yet" while following (empty state "Container
   hasn't started: Unschedulable", Follow off).
3. **Crash card:** previous container's last log lines and a "Previous logs" primary need a
   kubyl_logs hook (`open_previous(target)` or a ViewRequest option); dangling "·" in its facts.
4. **Clipping:** Logs view bar overflows at the dock ("rendere"), status line "Po…"; Events dock
   namespace chip "All r"; inspector Network flows text "allow or bloc"; Helm filter placeholder;
   double ellipsis in dock event names; Overview attention names end-truncate.
5. **Sidebar scope card** still shows the active tab's namespace ("pay…", "argo…"): show only
   the context there; the namespace lives in each view bar.
6. **Loud good states:** "2/2 Nodes" banner pill, "Running" text in the Deployment Pods card,
   container state as coloured text without dot.
7. **Variants:** inspector layouts (tiles+tabs vs Helm kv+More vs Clusters form+footer); dock
   header pill tabs vs underline elsewhere; Helm sub-tabs underline vs Alerts segmented; filter
   field position per view (Helm right, Clusters left, Network inline); empty states (EmptyState
   vs centred text vs inline text vs explainer card); Helm Resources without card; YAML Editor
   toggles without the SwitchRow card.
8. **Alignment:** Overview "Needs attention" vs "Nodes" headers 4.5 pt apart (fixed 24 pt
   section header); dock time column min 44 pt in light; YAML "Editor" label 4 pt off its rows;
   Network Policy column red and ragged (tertiary text, fixed icon slot).
9. **Smaller:** sentence case in the sidebar ("Network Flows", "Config & Secrets", "Device
   Resources", "Access Control"); palette ranks hash-named Events right after Deployments;
   Clusters shows two selected-looking items and "Connect" next to "Switch to cluster"; empty
   YAML Diff pane takes a third of the height; "MCP not running" orange when off by choice;
   Overview row actions of different widths; time range shows no active segment when disabled;
   no red problem badges in the sidebar; Pods group-by-owner.

Verdict (PO): fine for a friendly alpha; fix 1, 2 and 5 before showing it widely.

- 2026-12-10: Round-3 fixes landed; round-4 screenshots and both reviews recorded here.

## Round 5

Screens: `design/screenshots/01–13` (2026-12-10; 07 is Argo CD Applications again, 13 a pending
pod). Fixed in round 5: palette readiness from whole objects; pending pods get a scheduling card
and their logs say the container hasn't started; crash card shows the previous container's last
lines with "Previous logs" primary; scope card shows the cluster only; the Details panel follows
the active tab's selection (no stale pod on another tab); Argo CD filter no longer collides with
Project; sidebar sentence case; events rank last in the palette; Operators/Helm sub-views are a
segmented control; Clusters one selection and "Connect & switch"; collapsed empty YAML diff.

Open after round 5, in order:

1. **Crash card:** a stray "Error" line under "Last exit code 1 (Error)"; status pill says Error
   while the table says CrashLoopBackOff (derive from the waiting reason first).
2. **Sidebar counts:** the red number is the total (54); show the total quiet and a red badge
   with the failing count.
3. **Palette preview** lost its facts: show ready x/y and age again (only Type and Namespace now).
4. **Pending pod:** Logs and Shell tiles enabled for a pod that never started.
5. **Clipping:** logs status line "0/s · P…"; dock event reasons "Failed..." with ASCII dots;
   Argo names end-truncate with mixed ellipsis glyphs ("…", "..", "‥"); middle truncation
   leaves a wide gap after "…".
6. **Network Policy column:** red text and a ragged icon slot; tertiary text, fixed 14 pt slot.
7. **Status variants:** inspector header IP/age as pills that wrap (make them meta text);
   "Watched" green twice in Clusters; selected filter chip filled with the text colour (heavy):
   use accent-soft or a raised neutral fill; "MCP not running" still yellow when it failed to
   start in the harness (expected) — verify off-by-choice is grey.
8. **Variants:** view-bar order per view (Pods / Argo / Helm / Network / Logs / Clusters / Alerts
   differ); two "More" (tile vs text dropdown); empty states in four styles; section headers in
   five styles; zero-count chips shown three ways.
9. **Smaller:** logs on a crash-looping pod sit on "reconnecting" (say back-off, point to
   Previous); Pods group-by-owner.

Verdict (PO): ready for a wide beta once 1–3 and the Argo collision are fixed (Argo done).

## Scope switcher (variant D)

Clusters and namespaces were confusing to switch: three places for clusters (scope card, sidebar
list, ⌘K) and a namespace dropdown in every view bar. Four variants were mocked
(`design/mockups/scope-switcher-variants.html`); the PO picked the toolbar path (per-tab scope),
the UI review the split scope card. Variant D combines both and is built:

- Every tab has its own scope. The sidebar's scope card shows the active tab's cluster (top row,
  opens the cluster picker) and namespace (field below, opens the namespace picker). Both change
  the active tab only (`kubyl_core::actions::ScopeActiveTab`, handled by the workspace): a list
  re-scopes or moves to the other cluster in place; a tab of one object opens that cluster's
  Overview. ⌥↵ in the namespace picker applies to every tab of the cluster, ⌘↵ adds a namespace
  to the tab's selection (the old multi-select of the list's dropdown).
- Recent (under the card) lists the last three other scopes (`KubeState::recent`).
- The cluster list at the bottom of the sidebar is gone, and with it sidebar folders, manual
  cluster order, the connected-only filter and the cluster row menu (connect, disconnect and the
  rest stay in the Clusters view). Lists and Events lost their namespace dropdowns.
- Split panes with different scopes name the differing part in their tab bar; the pane the card
  shows has an accent line under its tabs.
- A production cluster rings its avatar in orange and tints the card (`cluster_avatar`).

Review round on the build, fixed: pane label pushed tabs out and looked like a tab (now the
differing part only, no fill, 120 pt max, full scope in a tooltip); Recent rows truncated (avatar
plus namespace, aligned with the nav icons); the namespace row looked like a text field (no inner
border); sidebar counts ignored the tab's namespace; the picker listed pinned and current
namespaces anywhere (now current, then pinned, stars only on pinned or selected rows).

Open points of that round, fixed since: clusters without a color of their own get distinct
default colors (sorted by id, each takes its hashed color or the next free one); the namespace
picker shows pods per namespace and a red count of failing ones; a full tab strip shrinks its
inactive tabs (titles truncate, the × stays) before it scrolls; key hints are hidden whole when
they don't fit; a crash-looping pod stays CrashLoopBackOff between restarts in the table, the
header and its container row.

Cluster picker for many contexts (follow-up, built): Recent clusters first (the last other one
preselected, so ↵ goes back), then the user's folders, then the remaining contexts by
kubeconfig; each row has avatar, PROD, server, a check on the active cluster and its status. The
filter matches names, servers and folder names. Right-click a cluster to switch, connect or
disconnect, move it to a folder (or a new one, named in the filter field) or out of it;
right-click a folder to rename or delete it. Folders live in `kubyl_kube_core::folders` under
the state key the old sidebar list used, so its folders carry over.

Round 2 on the build (PO and UI review), fixed: the cluster picker listed a recent cluster again
in its folder (Recent now takes it out of the groups below); sidebar Recent rows name the cluster
in tertiary text after the namespace (`TreeRow::detail`); namespaces with failing pods follow the
current and pinned ones; both pickers share width (560 pt), the palette's top anchor, sans
section labels ("Current", "Pinned", "Failing pods", "Namespaces"; "Kubeconfig" with its path in
tertiary mono) and a check slot at the left; the cluster status is a dot with quiet text; the
failing badge has a fixed slot so counts align; "add to tab"; pin is ⌘P; the scope card shows
the layers icon for all namespaces.

Since fixed: a narrow list drops whole columns from the right (Age, Node, Restarts…; Name and
Status stay) instead of cutting headers and cells; when the tab titles don't fit, inactive tabs
show only their icon with the title in a tooltip.

Since fixed: pickers opened from the scope card drop down under it (`PickerAnchor`; from keys
or the palette they stay centered); the cluster picker has keys for connect/disconnect (⌘⌫)
and filing in a folder (⌘M, type an existing folder's name or a new one); the tab bar of a pane
without the keys dims; the PROD ring, label and card tint were checked against a context marked
production (`design/screenshots/18-production-scope.png`).
