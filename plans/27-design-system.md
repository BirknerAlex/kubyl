# Phase 27: Design system (Graphite/Paper themes, shell, components, views)

**Status:** in progress
**Depends on:** all
**Owns:** `crates/kubyl_ui`, `crates/kubyl` (shell); per-view commits in the feature crates
**Mockups:** `design/mockups/` 01–10 (open `index.html`)

## Goal

Kubyl gets its own look instead of the Zed one: Graphite (dark) and Paper (light) themes with an
Indigo accent, a floating glass sidebar with a scope card, per-view toolbars, an inspector made of
grouped cards, and views that lead with what needs attention. The rules are in "Design system" in
`plans/README.md`; the mockups are the reference.

The work goes outside in: tokens and fonts first (every view picks them up), then the shell and
the shared components, then the views one by one, so the app looks consistent after every step.

## Tasks

### Foundation (`kubyl_ui`)
- [x] Graphite and Paper tokens in `theme::Colors` (window, surface, surface-2, raised, lines,
  three text levels, accent + soft + strong, status colors + soft tints, prod orange); gpui-component
  and the editor theme mapped onto them; the token test checks the new values
- [x] Fonts: system UI font on macOS (`.SystemUIFont`), IBM Plex Sans elsewhere; IBM Plex Mono for data
- [x] Sizes from the mockups: toolbar 52, table row 32 / header 30, status bar 26, sidebar 236,
  inspector 340, radii 7 (controls) / 10–12 (cards, panels) / 14 (window, palette)

### Shell (`kubyl`, `kubyl_ui`)
- [x] Remove the title bar: traffic lights sit in the sidebar; Windows/Linux keep their window
  controls and app menu in the toolbar row
- [x] Sidebar as an inset rounded glass panel: scope card (cluster switcher with avatar, version,
  latency, PROD tint) at the top, sections Pinned / Cluster / Workloads / Resources / Platform,
  other clusters at the bottom; rows 28 px, accent-soft selection, problem badges
- [x] Per-view toolbar (52 px): title + subtitle from the active tab, the view's segmented
  switchers, the ⌘K field, dock toggles
- [x] Tab strip only when a pane has more than one tab
- [ ] Inspector (right dock): surface background, header (kind · namespace, mono name, status
  pills), quick-action tiles, underline tabs, grouped cards
- [ ] Status bar (26 px): connection, watches, metrics source on the left; the focused view's key
  hints on the right (replaces the per-view key-hint bar)

### Components (`kubyl_ui`)
- [ ] `DataTable`: 32 px rows, header styling, selected-row accent bar, group rows, middle
  truncation helper for names, usage bars against limits
- [ ] Chips as counter + filter, filter field with tokens, segmented control, `Card` / key-value
  rows, issue card, quick-action tiles, pills, toggles

### Views (one commit per crate)
- [x] Pods / resource lists (`kubyl_explorer`, `kubyl_resources`): status chips, group by owner,
  inline reasons, restart rate, problem card in the inspector (mockup 01)
- [x] Overview (`kubyl_overview`): health line, KPI cards with sparklines, attention list, nodes,
  activity feed (02)
- [x] Command palette (`kubyl_palette`): scope token, mixed results, preview pane with dry run (03)
- [x] YAML editor (`kubyl_yaml`): GitOps banner, inline diagnostics with fixes, check list (04)
- [x] Logs (`kubyl_logs`): multi-pod stream with pod colors, histogram, level chips, JSON rows (05)
- [x] Alerts (`kubyl_alerts`): grouped by severity, silence presets with match preview (06)
- [x] Argo CD / Flux (`kubyl_argocd`, `kubyl_flux`): status bar, tree on a dot grid, live↔git diff (07)
- [x] Helm (`kubyl_helm`): update column, revision timeline (08)
- [x] Network flows (`kubyl_netflow`): namespace frames, dropped edges, connection inspector (09)
- [x] Clusters / kubeconfig (`kubyl_kubeconfig`, `kubyl_kube`): cluster cards, prod protection,
  stepwise connection test (10)
- [ ] The remaining views follow the closest mockup's patterns

### Wrap-up
- [x] New screenshots in `design/screenshots/` for the README
- [x] `cargo fmt`, `clippy -D warnings`, `cargo test --workspace` green

## Handoff log

- 2026-12-10: Mockups replaced: `design/mockups/` now holds the 10 HTML screens (01 hand-written,
  02–10 from `build.py`); the old generator and its canvas are gone. Guidelines updated
  (`CLAUDE.md`, `AGENTS.md`, `README.md`, "Design system" in `plans/README.md`).
- 2026-12-10: Implementation, on `chore/gpui-official`:
  - Shell: no title bar; `WindowToolbar` (title/subtitle from the active tab, ⌘K, bell, dock
    toggles) above center + right dock; floating sidebar with `SidebarDragStrip` (traffic lights)
    and `ScopeCard`; the sidebar shows only the active cluster's navigation (flat section titles)
    and pins a cluster switcher grouped by sidebar folder at the bottom (`SidebarSection::fills`).
  - Views restyled per crate (overview/security/cost, palette, YAML, logs, alerts, Argo CD/Flux,
    Helm, netflow, clusters/kubeconfig, explorer lists and inspector).
  - Contrast: Paper text/status tokens darkened, primary fills on `accent_strong`, and
    `tokens_meet_contrast` keeps the pairs above WCAG thresholds. `Tone::Info` is grey (accent is
    never a status).
  - Screenshots: `design/screenshots/01-pods.png` … `11-pods-light.png` (kind, scratch
    kubeconfig); the `phase-*` screenshots remain as the per-phase record.
  - Open: several crates carry local copies of segmented controls, filter chips, cards, toggles and
    view bars; these move into shared `kubyl_ui` components next (UI review pending). The status
    bar doesn't take the focused view's key hints yet; the inspector's quick-action tiles and
    middle truncation are not built.
