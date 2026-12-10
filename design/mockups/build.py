#!/usr/bin/env python3
"""Builds mockup screens 02–10 and index.html from the shared parts of 01-pods.html.

01-pods.html is the hand-written source of truth for tokens, icons and the sidebar.
Run: python3 design/mockups/build.py
"""
import math
import os
import random
import re

HERE = os.path.dirname(os.path.abspath(__file__))
SRC = open(os.path.join(HERE, "01-pods.html"), encoding="utf-8").read()

CSS = re.search(r"<style>(.*?)</style>", SRC, re.S).group(1)
SYMBOLS = re.search(r'(<svg width="0" height="0".*?</svg>)\s*<div class="pagebar">', SRC, re.S).group(1)
SIDEBAR = re.search(r'(<aside class="side">.*?</aside>)', SRC, re.S).group(1)
MAIN01 = re.search(r'(<section class="main">.*?</section>)', SRC, re.S).group(1)
INSP01 = re.search(r'(<aside class="insp">.*?</aside>)', SRC, re.S).group(1)

EXTRA_SYMBOLS = """
<svg width="0" height="0" style="position:absolute">
  <symbol id="bolt" viewBox="0 0 24 24"><path d="M13 2 4 14h7l-1 8 9-12h-7z"/></symbol>
  <symbol id="cpu" viewBox="0 0 24 24"><rect x="5" y="5" width="14" height="14" rx="2"/><rect x="9" y="9" width="6" height="6"/><path d="M9 2v3M15 2v3M9 19v3M15 19v3M2 9h3M2 15h3M19 9h3M19 15h3"/></symbol>
  <symbol id="mem" viewBox="0 0 24 24"><rect x="3" y="7" width="18" height="10" rx="1.5"/><path d="M7 7v10M11 7v10M15 7v10M6 17v3M18 17v3"/></symbol>
  <symbol id="srv" viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="7" rx="1.5"/><rect x="3" y="13" width="18" height="7" rx="1.5"/><path d="M7 7.5h.01M7 16.5h.01"/></symbol>
  <symbol id="undo" viewBox="0 0 24 24"><path d="M9 14 4 9l5-5"/><path d="M4 9h11a5 5 0 0 1 0 10h-3"/></symbol>
  <symbol id="pause" viewBox="0 0 24 24"><path d="M8 5v14M16 5v14"/></symbol>
  <symbol id="mute" viewBox="0 0 24 24"><path d="M6 8a6 6 0 0 1 9.3-5M18 8c0 7 3 9 3 9H9M3 3l18 18M10.3 21a1.94 1.94 0 0 0 3.4 0"/></symbol>
  <symbol id="ext" viewBox="0 0 24 24"><path d="M14 4h6v6M20 4l-9 9M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5"/></symbol>
  <symbol id="diff" viewBox="0 0 24 24"><path d="M12 3v8M8 7h8M8 17h8M5 21h14"/></symbol>
  <symbol id="form" viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="5" rx="1.5"/><rect x="3" y="13" width="18" height="5" rx="1.5"/></symbol>
  <symbol id="sync" viewBox="0 0 24 24"><path d="M20 11a8 8 0 0 0-14.9-3M4 13a8 8 0 0 0 14.9 3"/><path d="M4 4v4h4M20 20v-4h-4"/></symbol>
  <symbol id="arrow" viewBox="0 0 24 24"><path d="M5 12h14M13 6l6 6-6 6"/></symbol>
  <symbol id="shield" viewBox="0 0 24 24"><path d="M12 3 4 6v6c0 5 3.5 8 8 9 4.5-1 8-4 8-9V6z"/></symbol>
  <symbol id="folder" viewBox="0 0 24 24"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></symbol>
  <symbol id="plus" viewBox="0 0 24 24"><path d="M12 5v14M5 12h14"/></symbol>
  <symbol id="tag" viewBox="0 0 24 24"><path d="M3 12V4a1 1 0 0 1 1-1h8l9 9-9 9z"/><circle cx="8" cy="8" r="1.3"/></symbol>
  <symbol id="copy" viewBox="0 0 24 24"><rect x="8" y="8" width="13" height="13" rx="2"/><path d="M4 16V5a1 1 0 0 1 1-1h11"/></symbol>
  <symbol id="cmd" viewBox="0 0 24 24"><path d="M9 6a3 3 0 1 0-3 3h12a3 3 0 1 0-3-3v12a3 3 0 1 0 3-3H6a3 3 0 1 0 3 3z"/></symbol>
</svg>"""

# Components shared by screens 02–10 (on top of 01's CSS).
SHARED_CSS = """
.win.noinsp{grid-template-columns:236px 1fr}
.win.noinsp .status{grid-column:2/-1}
.body{flex:1;overflow:hidden;padding:4px 18px 16px;display:flex;flex-direction:column;gap:14px;min-height:0}
.panel{background:var(--surface);border:1px solid var(--line);border-radius:12px;overflow:hidden}
.panel .ph{height:38px;display:flex;align-items:center;gap:8px;padding:0 14px;border-bottom:1px solid var(--line);font-size:12.5px;font-weight:600}
.panel .ph .r{margin-left:auto;font-weight:400;color:var(--text-3);font-size:11.5px;display:flex;gap:8px;align-items:center}
.lnk{color:var(--accent)}
.sp{display:block}
.btn.ghost{background:transparent}
.btn.danger{color:var(--err)}
.btn.sm{height:24px;padding:0 8px;font-size:11.5px}
.mini-seg{display:flex;background:var(--surface-2);border:1px solid var(--line);border-radius:7px;padding:2px}
.mini-seg div{padding:2px 8px;border-radius:5px;font-size:11.5px;color:var(--text-3)}
.mini-seg div.on{background:var(--raised);color:var(--text);box-shadow:0 0 0 .5px var(--line-strong)}
.empty{color:var(--text-3)}
.ok-t{color:var(--ok)}.warn-t{color:var(--warn)}.err-t{color:var(--err)}
.kbdrow{display:flex;gap:3px}
.btn{white-space:nowrap;flex:none}
.cmd{flex-shrink:1;min-width:150px;overflow:hidden}
.warnbox{display:flex;gap:8px;padding:10px 11px;border-radius:9px;background:var(--warn-soft);color:var(--warn);font-size:12px;align-items:flex-start}
.warnbox svg{margin-top:1px;flex:none}
.warnbox span{color:var(--text-2)}
"""

PAGE = """<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Kubyl mockups · {num} {name}</title>
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>{css}{shared}{page_css}</style>
</head>
<body data-theme="dark">
{symbols}
{extra_symbols}
<div class="pagebar">
  <div><b>Kubyl mockups</b> · {num} / 10 · {name}</div>
  <div class="toggle"><button class="on" data-t="dark">Graphite</button><button data-t="light">Paper</button></div>
</div>

<div class="win{win_cls}">
{sidebar}
{main}
{insp}
  <footer class="status">
    <span class="g"><span class="dot"></span>Connected · 6 ms</span>
    <span class="g">24 Watches</span>
    <span class="g">Prometheus</span>
    <span class="grow"></span>
    {hints}
  </footer>
{overlay}
</div>

<div class="notes">{notes}</div>

<script>
document.querySelectorAll('.toggle button').forEach(b=>b.onclick=()=>{{
  document.body.dataset.theme=b.dataset.t;
  document.querySelectorAll('.toggle button').forEach(x=>x.classList.toggle('on',x===b));
}});
</script>
</body>
</html>
"""


def ic(name, cls="i"):
    return f'<svg class="{cls}"><use href="#{name}"/></svg>'


def hints(*pairs):
    out = []
    for keys, label in pairs:
        k = "".join(f"<kbd>{x}</kbd>" for x in keys.split(" "))
        out.append(f'<span class="hint">{k} {label}</span>')
    return "\n    ".join(out)


def notes(*blocks):
    out = []
    for i, (title, items) in enumerate(blocks, 1):
        lis = "".join(f"<li>{x}</li>" for x in items)
        out.append(f'<div class="note"><h3><i>{i}</i>{title}</h3><ul>{lis}</ul></div>')
    return "\n  ".join(out)


def sidebar(active):
    s = SIDEBAR.replace('class="item on"', 'class="item"')
    if active:
        s = re.sub(r'<div class="item">(<svg class="i"><use href="#[a-z]+"/></svg>' + re.escape(active) + r')',
                   r'<div class="item on">\1', s, count=1)
    return s


def toolbar(title, sub, seg=None, right=""):
    segs = ""
    if seg:
        segs = '<div class="seg">' + "".join(
            f'<div class="{"on" if on else ""}">{ic(icon, "i s") if icon else ""}{label}</div>'
            for icon, label, on in seg) + "</div>"
    return f"""<div class="toolbar">
      <div class="title"><b>{title}</b><span>{sub}</span></div>
      {segs}
      <div class="grow"></div>
      {right}
      <div class="cmd">{ic("search", "i s")}Go to or run…<span class="k"><kbd>⌘</kbd> <kbd>K</kbd></span></div>
      <div class="tb">{ic("sidebar")}</div>
    </div>"""


def spark(vals, w, h, color, fill=True, sw=1.5):
    lo, hi = min(vals), max(vals)
    rng = (hi - lo) or 1
    pts = [(i * w / (len(vals) - 1), h - 2 - (v - lo) / rng * (h - 6)) for i, v in enumerate(vals)]
    d = "M" + " L".join(f"{x:.1f},{y:.1f}" for x, y in pts)
    area = d + f" L{w},{h} L0,{h} Z"
    gid = f"g{random.randint(0, 10**9)}"
    grad = (f'<defs><linearGradient id="{gid}" x1="0" y1="0" x2="0" y2="1">'
            f'<stop offset="0" stop-color="{color}" stop-opacity=".28"/>'
            f'<stop offset="1" stop-color="{color}" stop-opacity="0"/></linearGradient></defs>')
    a = f'<path d="{area}" fill="url(#{gid})"/>' if fill else ""
    return (f'<svg class="sp" width="{w}" height="{h}" viewBox="0 0 {w} {h}" preserveAspectRatio="none">'
            f'{grad}{a}<path d="{d}" fill="none" stroke="{color}" stroke-width="{sw}" stroke-linejoin="round"/></svg>')


def walk(n, start, vol, lo=0, hi=100, seed=1):
    r = random.Random(seed)
    v, out = start, []
    for _ in range(n):
        v = max(lo, min(hi, v + r.uniform(-vol, vol)))
        out.append(v)
    return out


PAGES = []


def page(num, slug, name, active, main, insp="", page_css="", hint=(), note=(), overlay="", noinsp=False):
    PAGES.append(dict(num=num, slug=slug, name=name, active=active, main=main, insp=insp,
                      page_css=page_css, hints=hints(*hint), notes=notes(*note), overlay=overlay,
                      win_cls=" noinsp" if noinsp else ""))


# ═══════════════════════════════════════ 02 Overview ═══════════════════════════════════════
random.seed(2)
cpu = walk(48, 40, 6, 20, 70, 3)
mem = walk(48, 58, 3, 45, 75, 4)
rps = walk(48, 50, 10, 10, 95, 5)


def kpi(icon, label, value, unit, sub, spk, tone=""):
    return f"""<div class="kpi">
      <div class="kl">{ic(icon, "i s")}{label}</div>
      <div class="kv2"><b>{value}</b><span>{unit}</span></div>
      <div class="ks {tone}">{sub}</div>
      {spk}
    </div>"""


def node_row(name, role, cpu_p, mem_p, pods, cond="Ready", tone="ok"):
    def b(p):
        c = "hi" if p >= 80 else ""
        return f'<div class="nb"><div class="tr"><i class="{c}" style="width:{p}%"></i></div><span>{p}%</span></div>'
    return f"""<tr class="row"><td><div class="nm mono"><span class="id">{name}</span></div></td>
      <td>{b(cpu_p)}</td><td>{b(mem_p)}</td>
      <td class="r mono">{pods}</td><td><span class="st {tone}"><span class="dot {'' if tone=='ok' else tone}"></span>{cond}</span></td></tr>"""


def attn(tone, kind, name, msg, action):
    return f"""<div class="at">
      <span class="dot {tone}"></span>
      <div class="am"><div><span class="muted">{kind}</span> <span class="mono">{name}</span></div><div class="msg">{msg}</div></div>
      <span class="btn sm">{action}</span>
    </div>"""


ov_main = f"""<section class="main">
    {toolbar("Overview", "kind-kubyl-dev · all namespaces",
             right='<div class="mini-seg"><div>1h</div><div class="on">6h</div><div>24h</div><div>7d</div></div>')}
    <div class="body">
      <div class="health">
        <span class="hi-ic">{ic("alert")}</span>
        <div><b>3 things need attention</b><span>1 pod crashing · 1 pending · 1 Kustomization failing</span></div>
        <span class="grow"></span>
        <span class="chip">{ic("check", "i s")}3/3 Nodes</span><span class="chip">{ic("check", "i s")}Control Plane</span><span class="chip">{ic("check", "i s")}7/7 Flux controllers</span>
      </div>
      <div class="kpis">
        {kpi("cpu", "CPU", "42", "% of 12 cores", "Requests 61 % · Limits 140 %", spark(cpu, 230, 38, "#8b8cff"))}
        {kpi("mem", "Memory", "58", "% of 48 GiB", "Requests 72 %", spark(mem, 230, 38, "#4fcf8d"))}
        {kpi("box", "Pods", "87", "/ 110 Running", "<span class='err-t'>1 crashing</span> · <span class='warn-t'>1 Pending</span> · 21 Completed", spark(walk(48, 80, 2, 70, 90, 9), 230, 38, "#a4a6b3"), "")}
        {kpi("bolt", "Requests", "1.4k", "/s Ingress", "p95 182 ms · 0.3 % 5xx", spark(rps, 230, 38, "#f2b84b"))}
      </div>
      <div class="cols">
        <div class="panel">
          <div class="ph">Needs attention<span class="r">sorted by severity</span></div>
          {attn("err", "Pod", "payments/payment-gateway-…x2kq9", "CrashLoopBackOff · 30 restarts in 2 h · <span class='mono'>STRIPE_API_KEY is not set</span>", "Logs")}
          {attn("err", "Kustomization", "flux-demo/broken", "Path not found: <span class='mono'>./does-not-exist</span>", "Open")}
          {attn("warn", "Pod", "payments/invoice-renderer-pending", "Unschedulable · 0/3 nodes: Insufficient cpu (requests 4 cores)", "Why?")}
          {attn("warn", "Certificate", "ingress/shop-tls", "Expires in 9 days · cert-manager is not renewing (Issuer not ready)", "Open")}
        </div>
        <div class="panel">
          <div class="ph">Nodes<span class="r">3 Ready · v1.37.0</span></div>
          <table>
            <colgroup><col style="width:25%"><col style="width:21%"><col style="width:21%"><col style="width:10%"><col style="width:23%"></colgroup>
            <thead><tr><th>Name</th><th>CPU</th><th>Memory</th><th class="r">Pods</th><th>Condition</th></tr></thead>
            <tbody>
              {node_row("control-plane", "control", 23, 41, 14)}
              {node_row("worker", "worker", 48, 63, 38)}
              {node_row("worker2", "worker", 86, 71, 35, "Pressure", "warn")}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  </section>"""


def ev(t, tone, kind, name, reason, msg):
    icn = {"err": "alert", "warn": "alert", "": "check"}[tone]
    return f"""<div class="ev"><span class="t">{t}</span><span class="ei {tone}">{ic(icn, "i s")}</span>
      <div><div><span class="muted">{kind}</span> <span class="mono">{name}</span> <span class="{tone}-t">{reason}</span></div><div class="msg">{msg}</div></div></div>"""


ov_insp = f"""<aside class="insp">
    <div class="ih"><div class="k">{ic("bell", "i s")}Activity<span class="x"><span class="mini-seg"><div class="on">Warnings</div><div>All</div></span></span></div></div>
    <div class="evs">
      <div class="evh">Last 15 minutes</div>
      {ev("4s", "err", "Pod", "payment-gateway-…x2kq9", "BackOff", "Back-off restarting failed container api")}
      {ev("19s", "warn", "Alert", "flux-demo/all-errors", "DispatchFailed", "postMessage failed: connection refused")}
      {ev("34s", "err", "Kustomization", "flux-demo/broken", "ArtifactFailed", "kustomization path not found")}
      {ev("1m", "warn", "Pod", "invoice-renderer-pending", "FailedScheduling", "0/3 nodes available: 3 Insufficient cpu")}
      {ev("2m", "warn", "Node", "worker2", "MemoryPressure", "Node condition MemoryPressure is now: True")}
      <div class="evh">Earlier</div>
      {ev("6m", "", "Deployment", "checkout-api", "ScalingReplicaSet", "Scaled up replica set 6fd79cf5d8 to 3")}
      {ev("9m", "", "HelmRelease", "podinfo", "InstallSucceeded", "Helm install succeeded, chart podinfo@6.15.0")}
      {ev("12m", "warn", "Certificate", "ingress/shop-tls", "Issuing", "Issuer letsencrypt-prod not ready")}
    </div>
  </aside>"""

ov_css = """
.health{display:flex;align-items:center;gap:12px;padding:12px 14px;border-radius:12px;background:linear-gradient(90deg,var(--warn-soft),transparent 70%);border:1px solid var(--line)}
.health .hi-ic{width:30px;height:30px;border-radius:8px;background:var(--warn-soft);color:var(--warn);display:grid;place-items:center}
.health b{display:block;font-size:13.5px}
.health span{color:var(--text-2);font-size:12px}
.health .chip{color:var(--ok);border-color:var(--line)}
.kpis{display:grid;grid-template-columns:repeat(4,1fr);gap:12px}
.kpi{background:var(--surface);border:1px solid var(--line);border-radius:12px;padding:12px 14px 0;overflow:hidden}
.kpi .kl{display:flex;gap:6px;align-items:center;color:var(--text-3);font-size:12px}
.kpi .kv2{margin-top:6px;display:flex;align-items:baseline;gap:6px}
.kpi .kv2 b{font-size:26px;font-weight:600;letter-spacing:-.02em;font-variant-numeric:tabular-nums}
.kpi .kv2 span{color:var(--text-3);font-size:12px}
.kpi .ks{font-size:11.5px;color:var(--text-2);margin:2px 0 8px}
.kpi .sp{margin:0 -14px;width:calc(100% + 28px)}
.cols{display:grid;grid-template-columns:1fr 1fr;gap:12px;flex:1;min-height:0}
.at{display:flex;gap:10px;align-items:flex-start;padding:11px 14px;border-bottom:1px solid var(--line)}
.at:last-child{border-bottom:0}
.at .dot{margin-top:5px}
.at .am{flex:1;min-width:0;font-size:12.5px}
.at .msg{color:var(--text-3);font-size:12px;margin-top:2px}
.nb{display:flex;align-items:center;gap:6px}
.nb .tr{flex:1;height:5px;border-radius:3px;background:var(--line-strong);overflow:hidden;position:relative}
.nb .tr i{position:absolute;inset:0 auto 0 0;background:var(--accent);border-radius:3px}
.nb .tr i.hi{background:var(--warn)}
.nb span{font-size:11px;color:var(--text-2);width:30px;text-align:right}
.panel table td{height:38px}
.evs{flex:1;overflow:hidden;padding:4px 8px}
.evh{font-size:11px;font-weight:600;color:var(--text-3);padding:10px 8px 6px}
.ev{display:grid;grid-template-columns:30px 18px 1fr;gap:6px;padding:7px 8px;border-radius:8px;font-size:12px}
.ev:hover{background:var(--hover)}
.ev .t{color:var(--text-3);font-size:11px;padding-top:1px;font-variant-numeric:tabular-nums}
.ev .ei{color:var(--text-3)} .ev .ei.err{color:var(--err)} .ev .ei.warn{color:var(--warn)}
.ev .msg{color:var(--text-3);font-size:11.5px;margin-top:1px}
.ev .mono{font-size:11.5px}
"""

page("02", "overview", "Cluster Overview", "Overview", ov_main, ov_insp, ov_css,
     hint=(("G O", "Overview"), ("G A", "Alerts"), ("↵", "Open")),
     note=(("The answer first, then the data", [
         "<b>Health line</b>: one sentence on what is going on, plus green checks for everything that is fine.",
         "<b>“Needs attention”</b> collects problems from pods, Flux, certificates and nodes in one place, each with the right next action."]),
           ("Metrics with context", [
               "<b>KPI cards</b> with a sparkline over the selected range (1h/6h/24h/7d).",
               "<b>Requests vs. limits</b> right below usage, so overcommit is visible.",
               "<b>Node table</b> with bars; pressure conditions (MemoryPressure) are colored."]),
           ("Activity in the inspector", [
               "<b>Event feed</b> in the inspector, warnings only by default, grouped by time.",
               "<b>Keyboard:</b> <kbd>G</kbd> <kbd>O</kbd> jumps to the overview from anywhere (Vim-style go-to sequences)."])))

# ═══════════════════════════════════════ 03 Command Palette ═══════════════════════════════════════


def pr(icon, label, meta, kind, sel=False, keys=""):
    k = f'<span class="kbdrow">{"".join(f"<kbd>{x}</kbd>" for x in keys.split())}</span>' if keys else ""
    return f"""<div class="pi{' sel' if sel else ''}">{ic(icon)}<span class="pl">{label}</span><span class="pm">{meta}</span><span class="pk">{kind}</span>{k}</div>"""


pal_overlay = f"""<div class="scrim"></div>
  <div class="pal">
    <div class="pin-row">
      <span class="scope-tok">{ic("box", "i s")}Deployment payment-gateway</span>
      <input value="restart" readonly><span class="caret"></span>
      <span class="pctx">kind-kubyl-dev · payments</span>
    </div>
    <div class="pfx">
      <span class="on">All</span><span><b>:</b> Resources</span><span><b>&gt;</b> Actions</span><span><b>@</b> Contexts</span><span><b>#</b> Namespaces</span><span><b>/</b> Filters</span><span><b>?</b> Help</span>
    </div>
    <div class="pbody">
      <div class="plist">
        <div class="psec">Actions for payment-gateway</div>
        {pr("sync", "Rollout <u>restart</u>", "Deployment", "Action", True, "⇧ R")}
        {pr("layers", "Scale…", "1 replica", "Action", False, "⇧ S")}
        {pr("undo", "Roll back to revision 2", "3 h ago", "Action")}
        {pr("pause", "Pause rollout", "", "Action", False, "P")}
        <div class="psec">Resources</div>
        {pr("box", "payment-gateway-557f6f85b4-x2kq9", "Pod · CrashLoopBackOff", "<span class='err-t'>●</span>")}
        {pr("globe", "payment-gateway", "Service · :8443", "")}
        {pr("key", "payment-gateway-env", "Secret · 3 keys", "")}
        <div class="psec">Recent</div>
        {pr("doc", "Logs: checkout-api", "5 min ago", "")}
        {pr("cmd", "Switch context to prod-eu-west-1", "", "<span style='color:var(--prod);font-weight:600'>PROD</span>")}
      </div>
      <div class="pprev">
        <div class="pv-h">{ic("sync")}<div><b>Rollout restart</b><span>kubectl rollout restart</span></div></div>
        <p>Sets <span class="mono">restartedAt</span> in the pod template. Pods are replaced according to the RollingUpdate strategy.</p>
        <div class="card">
          <div class="kv"><span class="k">Affected</span><span class="v">1 pod (0 ready)</span></div>
          <div class="kv"><span class="k">Strategy</span><span class="v">25 % surge · 25 % unavail.</span></div>
          <div class="kv"><span class="k">Dry run</span><span class="v ok-t">{ic("check", "i s")}Accepted by server</span></div>
        </div>
        <div class="warnbox">{ic("alert", "i s")}<span>A restart probably won’t fix the crash: <span class="mono">STRIPE_API_KEY</span> is missing from the Secret.</span></div>
        <div class="pv-b"><span class="btn ghost">Open Secret</span><span class="btn p">Restart <kbd style="background:rgba(255,255,255,.18);color:#fff;border-color:transparent">↵</kbd></span></div>
      </div>
    </div>
    <div class="pfoot"><span><kbd>↵</kbd> run</span><span><kbd>⌘</kbd><kbd>↵</kbd> open in split</span><span><kbd>⇥</kbd> actions for selection</span><span><kbd>⌫</kbd> remove scope</span><span class="grow"></span><span><kbd>esc</kbd></span></div>
  </div>"""

pal_css = """
.scrim{position:absolute;inset:0;background:rgba(8,8,12,.45);backdrop-filter:blur(2px);z-index:5}
[data-theme="light"] .scrim{background:rgba(240,240,248,.55)}
.pal{position:absolute;z-index:6;left:50%;top:86px;transform:translateX(-50%);width:860px;border-radius:14px;background:var(--raised);
     border:1px solid var(--line-strong);box-shadow:0 30px 90px rgba(0,0,0,.55);overflow:hidden}
.pin-row{display:flex;align-items:center;gap:8px;height:54px;padding:0 16px;border-bottom:1px solid var(--line)}
.scope-tok{display:inline-flex;align-items:center;gap:6px;height:26px;padding:0 9px;border-radius:7px;background:var(--accent-soft);color:var(--accent);font-size:12.5px;white-space:nowrap}
.pin-row input{all:unset;font-size:17px;color:var(--text);width:auto}
.caret{width:2px;height:20px;background:var(--accent);margin-left:-6px}
.pctx{margin-left:auto;color:var(--text-3);font-size:12px}
.pfx{display:flex;gap:4px;padding:8px 12px;border-bottom:1px solid var(--line)}
.pfx span{font-size:12px;color:var(--text-3);padding:3px 9px;border-radius:6px}
.pfx span b{color:var(--accent);font-family:var(--mono)}
.pfx span.on{background:var(--hover);color:var(--text)}
.pbody{display:grid;grid-template-columns:1fr 330px;height:470px}
.plist{padding:4px 8px;border-right:1px solid var(--line);overflow:hidden}
.psec{font-size:11px;font-weight:600;color:var(--text-3);padding:10px 10px 4px}
.pi{display:flex;align-items:center;gap:10px;height:34px;padding:0 10px;border-radius:8px;color:var(--text-2)}
.pi svg{color:var(--text-3)}
.pi .pl{color:var(--text);white-space:nowrap}
.pi .pl u{text-decoration:none;color:var(--accent);font-weight:600}
.pi .pm{color:var(--text-3);font-size:12px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.pi .pk{margin-left:auto;font-size:11.5px;color:var(--text-3)}
.pi.sel{background:var(--accent-strong);color:#fff}
.pi.sel svg,.pi.sel .pm,.pi.sel .pk,.pi.sel .pl,.pi.sel .pl u{color:#fff}
.pi.sel kbd{background:rgba(255,255,255,.18);border-color:transparent;color:#fff}
.pprev{padding:16px;display:flex;flex-direction:column;gap:12px;background:var(--surface)}
.pv-h{display:flex;gap:10px;align-items:center}
.pv-h>svg{width:34px;height:34px;padding:8px;border-radius:9px;background:var(--accent-soft);color:var(--accent)}
.pv-h b{display:block;font-size:14px}.pv-h span{font:11.5px var(--mono);color:var(--text-3)}
.pprev p{color:var(--text-2);font-size:12.5px}
.pprev .card{margin:0}
.warnbox{display:flex;gap:8px;padding:10px 11px;border-radius:9px;background:var(--warn-soft);color:var(--warn);font-size:12px;align-items:flex-start}
.warnbox svg{margin-top:1px}
.warnbox span{color:var(--text-2)}
.pv-b{margin-top:auto;display:flex;gap:8px;justify-content:flex-end}
.pfoot{display:flex;gap:16px;align-items:center;height:36px;padding:0 14px;border-top:1px solid var(--line);font-size:11.5px;color:var(--text-3)}
.pfoot span{display:flex;gap:4px;align-items:center}
"""

page("03", "palette", "Command Palette", "Pods", MAIN01, INSP01, pal_css,
     hint=(("⌘ K", "Palette"),), overlay=pal_overlay,
     note=(("Context-aware", [
         "<b>Scope token</b>: opened on a selection, the palette shows actions for exactly that resource first. <kbd>⌫</kbd> removes the scope.",
         "<b>Mixed results</b> (actions, resources, recent) in one list; prefixes narrow it down for power users."]),
           ("Preview before running", [
               "<b>Right column</b> explains what will happen, how many pods are affected and whether the server-side dry run passes.",
               "<b>Smart hint</b>: if the action won’t fix the known problem (missing key), Kubyl says so and offers a better path."]),
           ("Spotlight feel", [
               "<b>Large input field</b>, selection in the accent color, shortcuts visible on each row so people learn them.",
               "<b>Prod contexts</b> carry their label here too; switching to one requires confirmation."])))

# ═══════════════════════════════════════ 04 YAML Editor ═══════════════════════════════════════
Y = [
    ("", "<k>apiVersion</k>: <s>apps/v1</s>"),
    ("", "<k>kind</k>: <s>Deployment</s>"),
    ("", "<k>metadata</k>:"),
    ("", "  <k>name</k>: <s>payment-gateway</s>"),
    ("", "  <k>namespace</k>: <s>payments</s>"),
    ("", "  <k>labels</k>:"),
    ("", "    <k>app</k>: <s>payment-gateway</s>"),
    ("", "    <k>team</k>: <s>payments</s>"),
    ("", "<k>spec</k>:"),
    ("m", "  <k>replicas</k>: <n>2</n>"),
    ("", "  <k>selector</k>:"),
    ("", "    <k>matchLabels</k>: { <k>app</k>: <s>payment-gateway</s> }"),
    ("", "  <k>template</k>:"),
    ("", "    <k>spec</k>:"),
    ("", "      <k>containers</k>:"),
    ("", "        - <k>name</k>: <s>api</s>"),
    ("", "          <k>image</k>: <s>ghcr.io/acme/payment-gw:2.14.1</s>"),
    ("", "          <k>envFrom</k>:"),
    ("a", "            - <k>secretRef</k>: { <k>name</k>: <s>payment-gateway-env</s> }"),
    ("", "          <k>resources</k>:"),
    ("", "            <k>requests</k>: { <k>cpu</k>: <s>25m</s>, <k>memory</k>: <s>32Mi</s> }"),
    ("", "            <k>limits</k>:"),
    ("", "              <k>cpu</k>: <s>250m</s>"),
    ("e", "              <k>memory</k>: <s class='sq'>128MB</s>"),
    ("", "          <k>ports</k>:"),
    ("", "            - <k>containerPort</k>: <n>8443</n>"),
    ("", "              <k>name</k>: <s>https</s>"),
]
ylines = []
for i, (mark, code) in enumerate(Y, 1):
    ylines.append(f'<div class="yl {mark}"><span class="ln">{i}</span><span class="gm"></span><span class="code">{code}</span></div>')
    if mark == "e":
        ylines.append("""<div class="diag"><span class="dg-i">✕</span><div><b>Invalid quantity “128MB”</b> · resources.limits.memory<br>
          <span class="muted">Kubernetes accepts <span class="mono">M</span> (10⁶) and <span class="mono">Mi</span> (2²⁰), but not “MB”.</span></div>
          <span class="btn sm">Change to <span class="mono">128Mi</span></span></div>""")

yaml_main = f"""<section class="main">
    {toolbar("payment-gateway", "Deployment · payments · resourceVersion 48213",
             seg=[("doc", "Edit", True), ("diff", "Diff", False), ("form", "Form", False)])}
    <div class="body" style="padding-left:8px;padding-right:0;padding-bottom:0;gap:0">
      <div class="managed">{ic("git", "i s")}<span><b>Managed by Flux</b> · Kustomization <span class="mono">apps/payments</span>. Changes made here are overwritten on the next reconcile (in 7 min).</span><span class="btn sm">Open in Git repo</span><span class="btn sm">Suspend reconcile</span></div>
      <div class="editor mono">{''.join(ylines)}</div>
      <div class="applybar">
        <span class="chg"><span class="m-dot m"></span>1 changed</span><span class="chg"><span class="m-dot a"></span>1 added</span><span class="chg err-t">✕ 1 error</span>
        <span class="grow"></span>
        <span class="muted" style="font-size:12px">Schema: apps/v1 from cluster</span>
        <span class="btn ghost">Discard</span>
        <span class="btn p" style="opacity:.45">Apply <kbd style="background:rgba(255,255,255,.18);color:#fff;border-color:transparent">⌘</kbd><kbd style="background:rgba(255,255,255,.18);color:#fff;border-color:transparent">↵</kbd></span>
      </div>
    </div>
  </section>"""

yaml_insp = f"""<aside class="insp">
    <div class="ih"><div class="k">{ic("shield", "i s")}Pre-apply checks</div></div>
    <div class="ib">
      <div class="chk"><span class="ci ok">{ic("check", "i s")}</span><div><b>YAML syntax</b><span>valid</span></div></div>
      <div class="chk"><span class="ci err">✕</span><div><b>OpenAPI schema</b><span>1 error on line 24</span></div></div>
      <div class="chk"><span class="ci idle">–</span><div><b>Server dry run</b><span>waiting for a valid schema</span></div></div>
      <div class="chk"><span class="ci warn">!</span><div><b>Managed by Flux</b><span>drift will be reverted</span></div></div>

      <div class="grp-t" style="margin-top:8px">Impact</div>
      <div class="card">
        <div class="kv"><span class="k">replicas</span><span class="v mono"><span class="del">1</span> → <span class="add">2</span></span></div>
        <div class="kv"><span class="k">envFrom</span><span class="v mono"><span class="add">+ secretRef payment-gateway-env</span></span></div>
        <div class="kv"><span class="k">Rollout</span><span class="v">New ReplicaSet, 2 pods</span></div>
      </div>

      <div class="grp-t">Secret reference</div>
      <div class="card">
        <div class="kv"><span class="k">Secret</span><span class="v"><a>payment-gateway-env</a><span class="ok-t">exists</span></span></div>
        <div class="kv"><span class="k">Keys</span><span class="v mono">STRIPE_API_KEY, DB_URL, …</span></div>
      </div>
      <p class="muted" style="font-size:11.5px;padding:0 4px">Secret values are never shown or logged.</p>
    </div>
  </aside>"""

yaml_css = """
.managed{display:flex;align-items:center;gap:8px;margin:0 18px 10px 10px;padding:8px 10px;border-radius:9px;background:var(--accent-soft);border:1px solid var(--accent-line);font-size:12px;color:var(--text-2)}
.managed svg{color:var(--accent)}
.managed b{color:var(--text)}
.managed span:nth-child(2){flex:1}
.editor{flex:1;border-top:1px solid var(--line);padding:8px 0;overflow:hidden;font-size:12.5px;line-height:21px;background:var(--surface)}
.yl{display:flex;height:21px}
.yl .ln{width:44px;text-align:right;padding-right:10px;color:var(--text-3);opacity:.7;flex:none}
.yl .gm{width:3px;flex:none;margin-right:12px}
.yl.m .gm{background:var(--accent)}
.yl.a .gm{background:var(--ok)}
.yl.a{background:var(--ok-soft)}
.yl.e{background:var(--err-soft)}
.yl.e .gm{background:var(--err)}
.code{white-space:pre;color:var(--text-2)}
.code k{color:#b4b6ff}
.code s{text-decoration:none;color:#7dd3a8}
.code n{color:#f2b84b}
[data-theme="light"] .code k{color:#4d4fe3}[data-theme="light"] .code s{color:#1f8a52}[data-theme="light"] .code n{color:#b86e00}
.code .sq{text-decoration:underline wavy var(--err);text-underline-offset:3px}
.diag{display:flex;gap:10px;align-items:flex-start;margin:4px 24px 6px 59px;padding:9px 11px;border-radius:9px;background:var(--raised);border:1px solid var(--line-strong);
      font:12px/1.45 var(--font);box-shadow:0 8px 24px rgba(0,0,0,.25)}
.diag .dg-i{width:18px;height:18px;border-radius:50%;background:var(--err-soft);color:var(--err);display:grid;place-items:center;font-size:10px;flex:none}
.diag div{flex:1}
.applybar{height:48px;display:flex;align-items:center;gap:10px;padding:0 18px 0 12px;border-top:1px solid var(--line)}
.chg{display:flex;gap:6px;align-items:center;font-size:12px;color:var(--text-2)}
.m-dot{width:8px;height:8px;border-radius:2px}.m-dot.m{background:var(--accent)}.m-dot.a{background:var(--ok)}
.chk{display:flex;gap:10px;align-items:center;padding:9px 6px;border-bottom:1px solid var(--line)}
.chk b{display:block;font-size:12.5px;font-weight:500}.chk span{color:var(--text-3);font-size:11.5px}
.ci{width:22px;height:22px;border-radius:50%;display:grid;place-items:center;font-size:11px;font-weight:700;flex:none}
.ci.ok{background:var(--ok-soft);color:var(--ok)}.ci.err{background:var(--err-soft);color:var(--err)}.ci.warn{background:var(--warn-soft);color:var(--warn)}.ci.idle{background:var(--idle-soft);color:var(--idle)}
.del{color:var(--err);text-decoration:line-through}.add{color:var(--ok)}
"""

page("04", "yaml", "YAML Editor", "Deployments", yaml_main, yaml_insp, yaml_css,
     hint=(("⌘ ↵", "Apply"), ("⌘ D", "Diff"), ("F8", "Next error"), ("esc", "Discard")),
     note=(("Catch errors before they happen", [
         "<b>Inline diagnostics</b> with an explanation and a one-click fix (“128MB” → “128Mi”).",
         "<b>Check list</b>: syntax, schema, server dry run, ownership; “Apply” is enabled only when everything is green."]),
           ("GitOps-aware", [
               "<b>Banner</b> when Flux or Argo manages the resource, with a countdown until it is overwritten.",
               "<b>Way out right next to it</b>: open in the Git repo or suspend reconcile."]),
           ("Understand the change", [
               "<b>Gutter markers</b> (changed/added) and an Edit · Diff · Form switch.",
               "<b>Impact card</b>: what the change actually does (new ReplicaSet, 2 pods); referenced Secrets are checked without showing values."])))

# ═══════════════════════════════════════ 05 Logs ═══════════════════════════════════════
r = random.Random(7)
hist = []
for i in range(60):
    v = r.randint(18, 46)
    e = r.choice([0, 0, 0, 0, 1, 2]) + (6 if i in (41, 42, 52) else 0)
    hist.append((v, e))
hbars = "".join(
    f'<div class="hb{" cur" if 36 <= i <= 47 else ""}"><i style="height:{v}px"></i><b style="height:{e*3}px"></b></div>'
    for i, (v, e) in enumerate(hist))

PODC = {"g7tmp": "#8b8cff", "lwd4f": "#4fcf8d", "mjwcn": "#f2b84b"}


def lg(t, pod, lvl, msg, cls=""):
    return (f'<div class="lr {cls}"><span class="lt">{t}</span><span class="lp" style="--c:{PODC[pod]}">{pod}</span>'
            f'<span class="lv {lvl.lower()}">{lvl}</span><span class="lm">{msg}</span></div>')


logs_main = f"""<section class="main">
    {toolbar("Logs", "Deployment checkout-api · 3 Pods · Container api",
             seg=[("doc", "Stream", True), ("grid", "Table", False)])}
    <div class="filters">
      <span class="chip on" style="background:transparent;color:var(--text);border-color:var(--line-strong)"><span class="sw" style="background:#8b8cff"></span>g7tmp</span>
      <span class="chip on" style="background:transparent;color:var(--text);border-color:var(--line-strong)"><span class="sw" style="background:#4fcf8d"></span>lwd4f</span>
      <span class="chip on" style="background:transparent;color:var(--text);border-color:var(--line-strong)"><span class="sw" style="background:#f2b84b"></span>mjwcn</span>
      <span class="vsep"></span>
      <span class="chip">Debug</span><span class="chip on">Info</span><span class="chip on" style="background:var(--warn);color:#1b1c21">Warn</span><span class="chip on" style="background:var(--err);color:#fff">Error</span>
      <span class="vsep"></span>
      <div class="q">{ic("search", "i s")}<span style="color:var(--text)">timeout</span><span class="grow"></span><span class="muted" style="font-size:11.5px;white-space:nowrap">3 of 14 · <kbd>⌘</kbd><kbd>G</kbd></span></div>
      <span class="chip">Last 15 min</span>
    </div>
    <div class="hist"><div class="hbars">{hbars}</div><div class="hax"><span>09:40</span><span>09:45</span><span>09:50</span><span>now</span></div></div>
    <div class="logs mono">
      {lg("09:51:02.114", "g7tmp", "INFO", "GET /v1/cart/8812 200 12ms")}
      {lg("09:51:02.219", "lwd4f", "INFO", "GET /v1/cart/8813 200 9ms")}
      {lg("09:51:02.480", "mjwcn", "WARN", "slow upstream payment-gateway:8443 (1.2s)")}
      {lg("09:51:03.004", "lwd4f", "ERROR", "POST /v1/checkout 502 – upstream <mark>timeout</mark> after 3000ms", "err")}
      <div class="lr json"><span class="lt"></span><span></span><span></span><span class="lm"><span class="jk">"order_id"</span>: <span class="js">"ord_9f2c"</span>,  <span class="jk">"upstream"</span>: <span class="js">"payment-gateway.payments.svc:8443"</span>,  <span class="jk">"attempt"</span>: <span class="jn">3</span>,  <span class="jk">"trace_id"</span>: <span class="js lnk">"4bf92f3577b34da6"</span></span></div>
      {lg("09:51:03.007", "lwd4f", "INFO", "circuit breaker payment-gateway → half-open")}
      {lg("09:51:03.311", "g7tmp", "INFO", "GET /healthz 200 1ms")}
      {lg("09:51:03.902", "mjwcn", "ERROR", "POST /v1/checkout 502 – upstream <mark class='cur'>timeout</mark> after 3000ms", "err cur")}
      {lg("09:51:04.120", "g7tmp", "INFO", "GET /v1/cart/8817 200 11ms")}
      {lg("09:51:04.555", "lwd4f", "WARN", "retry budget 80% used for payment-gateway")}
      {lg("09:51:05.010", "mjwcn", "INFO", "GET /v1/products?page=2 200 21ms")}
      {lg("09:51:05.640", "g7tmp", "ERROR", "POST /v1/checkout 502 – upstream <mark>timeout</mark> after 3000ms", "err")}
      {lg("09:51:06.002", "lwd4f", "INFO", "GET /v1/cart/8820 200 8ms")}
      {lg("09:51:06.413", "mjwcn", "INFO", "GET /healthz 200 1ms")}
      {lg("09:51:06.877", "g7tmp", "INFO", "GET /v1/cart/8821 200 10ms")}
    </div>
    <div class="follow"><span class="live"><span class="dot"></span>Following live · 1.2k lines/min</span><span class="grow"></span>
      <span class="btn sm ghost">{ic("pause", "i s")}Pause</span><span class="btn sm ghost">{ic("ext", "i s")}Pop out</span><span class="btn sm ghost">Export</span></div>
  </section>"""

logs_css = """
.sw{width:8px;height:8px;border-radius:2px}
.hist{margin:0 18px 6px;padding:8px 10px 4px;border-radius:10px;background:var(--surface);border:1px solid var(--line)}
.hbars{display:flex;align-items:flex-end;gap:2px;height:52px}
.hb{flex:1;display:flex;flex-direction:column-reverse;gap:1px}
.hb i{display:block;background:var(--line-strong);border-radius:2px 2px 0 0}
.hb b{display:block;background:var(--err);border-radius:2px 2px 0 0}
.hb.cur i{background:var(--accent-line)}
.hax{display:flex;justify-content:space-between;font-size:10.5px;color:var(--text-3);margin-top:4px}
.logs{flex:1;overflow:hidden;border-top:1px solid var(--line);margin-left:8px;padding:6px 0;font-size:12px;line-height:24px}
.lr{display:grid;grid-template-columns:112px 66px 56px 1fr;gap:8px;padding:0 18px 0 10px}
.lr:hover{background:var(--hover)}
.lt{color:var(--text-3)}
.lp{color:var(--c);position:relative;padding-left:10px}
.lp::before{content:"";position:absolute;left:0;top:8px;width:3px;height:9px;border-radius:2px;background:var(--c)}
.lv{font-size:10.5px;font-weight:600;color:var(--text-3)}
.lv.warn{color:var(--warn)}.lv.error{color:var(--err)}
.lm{color:var(--text-2);white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.lr.err{background:var(--err-soft)}
.lr.err .lm{color:var(--text)}
.lr.cur{box-shadow:inset 2px 0 0 var(--accent)}
mark{background:rgba(242,184,75,.28);color:inherit;border-radius:3px;padding:0 2px}
mark.cur{background:var(--warn);color:#1b1c21}
.lr.json{background:var(--err-soft);line-height:20px;padding-bottom:6px}
.lr.json .lm{white-space:normal;padding:6px 10px;border-radius:7px;background:rgba(0,0,0,.2);font-size:11.5px}
[data-theme="light"] .lr.json .lm{background:rgba(0,0,0,.04)}
.jk{color:#b4b6ff}.js{color:#7dd3a8}.jn{color:#f2b84b}
[data-theme="light"] .jk{color:#4d4fe3}[data-theme="light"] .js{color:#1f8a52}
.follow{height:40px;display:flex;align-items:center;gap:8px;padding:0 18px;border-top:1px solid var(--line)}
"""

page("05", "logs", "Logs", "Deployments", logs_main, "", logs_css, noinsp=True,
     hint=(("/", "Search"), ("⌘ G", "Next match"), ("F", "Follow"), ("W", "Wrap"), ("J", "JSON")),
     note=(("Many pods, one stream", [
         "<b>Deployment-level logs</b>: all pods merged, each with its own color, toggled with chips.",
         "<b>Follows newly created pods</b> too, so the stream survives restarts and rollouts."]),
           ("Volume at a glance", [
               "<b>Histogram</b> above the stream: error spikes in red, visible range highlighted; click to jump there.",
               "<b>Level chips</b> filter instantly; search counts matches and jumps with <kbd>⌘</kbd><kbd>G</kbd>."]),
           ("Structured logs", [
               "<b>JSON lines</b> expand into readable fields; <span class='mono'>trace_id</span> is a link (e.g. Tempo/Jaeger).",
               "<b>Full width</b>, no inspector; “Pop out” moves the stream to its own window for a second monitor."])))

# ═══════════════════════════════════════ 06 Alerts ═══════════════════════════════════════


def al(sev, name, summary, labels, since, count, sel=False, silenced=False):
    lab = "".join(f'<span class="lbl">{l}</span>' for l in labels)
    s = '<span class="pill n">' + ic("mute", "i s") + "silenced until 14:00</span>" if silenced else ""
    return f"""<div class="alr{' sel' if sel else ''}{' sil' if silenced else ''}">
      <span class="sev {sev}"></span>
      <div class="ab"><div class="an">{name}{s}</div><div class="as">{summary}</div><div class="al">{lab}</div></div>
      <div class="aside"><span>{since}</span><span class="muted">{count}</span></div>
    </div>"""


alerts_main = f"""<section class="main">
    {toolbar("Alerts", "Alertmanager · 9 firing · 2 silenced")}
    <div class="filters">
      <span class="chip on">Firing <span class="n">9</span></span><span class="chip">Pending <span class="n">1</span></span><span class="chip">Silenced <span class="n">2</span></span>
      <span class="vsep"></span>
      <div class="q">{ic("filter", "i s")}<span class="tok"><i>namespace</i> payments</span><span style="margin-left:4px">Filter labels…</span></div>
      <span class="chip">Group by: severity</span>
    </div>
    <div class="alist">
      <div class="agh"><span class="sev critical"></span>Critical<span class="muted">2</span></div>
      {al("critical", "KubePodCrashLooping", "Pod payments/payment-gateway-…x2kq9 is restarting (30× in 2 h)", ["namespace=payments", "container=api"], "2h 4m", "1 instance", True)}
      {al("critical", "TargetDown", "100 % of job=payment-gateway targets are down", ["job=payment-gateway"], "1h 58m", "1 instance")}
      <div class="agh"><span class="sev warning"></span>Warning<span class="muted">5</span></div>
      {al("warning", "KubeNodeMemoryPressure", "Node worker2 reports MemoryPressure", ["node=worker2"], "12m", "1 instance")}
      {al("warning", "KubePodNotReady", "invoice-renderer-pending has not been ready for over 15 min", ["namespace=payments"], "2h 15m", "1 instance")}
      {al("warning", "CertificateExpiringSoon", "ingress/shop-tls expires in 9 days", ["namespace=ingress"], "3d", "1 instance")}
      {al("warning", "CPUThrottlingHigh", "38 % throttling in checkout-api", ["namespace=payments", "container=api"], "47m", "3 instances", silenced=True)}
      <div class="agh"><span class="sev info"></span>Info<span class="muted">2</span></div>
      {al("info", "Watchdog", "Alerting pipeline is working", ["prometheus=monitoring/k8s"], "6d", "1 instance")}
    </div>
  </section>"""

alerts_insp = f"""<aside class="insp">
    <div class="ih">
      <div class="k"><span class="sev critical" style="width:8px;height:8px"></span>Critical · firing for 2h 4m<span class="x">{ic("x", "i s")}</span></div>
      <h2 style="font-family:var(--font);font-size:15px">KubePodCrashLooping</h2>
      <p class="muted" style="font-size:12.5px">Pod payments/payment-gateway-557f6f85b4-x2kq9 (container api) keeps restarting.</p>
    </div>
    <div class="actions" style="grid-template-columns:1fr 1fr">
      <div class="act" style="flex-direction:row;height:34px;gap:6px">{ic("box", "i s")}Open Pod</div>
      <div class="act" style="flex-direction:row;height:34px;gap:6px">{ic("ext", "i s")}Runbook</div>
    </div>
    <div class="ib">
      <div class="grp-t">Silence</div>
      <div class="card" style="padding:10px 11px">
        <div class="durs"><span>1 h</span><span class="on">4 h</span><span>Until 9:00 tomorrow</span><span>Custom…</span></div>
        <div class="match mono"><span class="lbl">alertname=KubePodCrashLooping</span><span class="lbl">namespace=payments</span><span class="lbl add-lbl">+ Matcher</span></div>
        <div class="kv" style="padding:0;border:0;margin-top:8px"><span class="k">Comment</span><span class="v muted">STRIPE_API_KEY fix in progress</span></div>
        <div style="display:flex;justify-content:space-between;align-items:center;margin-top:10px"><span class="muted" style="font-size:11.5px">Matches 1 firing alert</span><span class="btn p sm">{ic("mute", "i s")}Silence</span></div>
      </div>
      <div class="grp-t">History · 24 h</div>
      <div class="card" style="padding:10px 11px 6px">
        <div class="tl"><i style="left:0;width:18%"></i><i style="left:40%;width:6%"></i><i style="left:91%;width:9%"></i></div>
        <div class="hax"><span>yesterday 10:00</span><span>now</span></div>
      </div>
      <div class="grp-t">Labels</div>
      <div class="card"><div class="labels">
        <span class="lbl"><b>severity=</b>critical</span><span class="lbl"><b>namespace=</b>payments</span><span class="lbl"><b>pod=</b>payment-gateway-…x2kq9</span><span class="lbl"><b>container=</b>api</span><span class="lbl"><b>job=</b>kube-state-metrics</span>
      </div></div>
      <div class="grp-t">Rule</div>
      <div class="card"><div class="kv"><span class="k">Expr</span><span class="v mono" style="font-size:11px">increase(kube_pod_container_status_restarts_total[10m]) &gt; 0</span></div>
        <div class="kv"><span class="k">for</span><span class="v mono">15m</span></div></div>
    </div>
  </aside>"""

alerts_css = """
.alist{flex:1;overflow:hidden;border-top:1px solid var(--line);margin-left:8px}
.agh{display:flex;gap:8px;align-items:center;height:32px;padding:0 18px 0 10px;font-size:12px;font-weight:600;background:var(--surface-2);border-bottom:1px solid var(--line)}
.sev{width:9px;height:9px;border-radius:3px;display:inline-block;flex:none}
.sev.critical{background:var(--err)}.sev.warning{background:var(--warn)}.sev.info{background:var(--idle)}
.alr{display:flex;gap:12px;padding:11px 18px 11px 10px;border-bottom:1px solid var(--line);align-items:flex-start}
.alr .sev{margin-top:4px}
.alr:hover{background:var(--hover)}
.alr.sel{background:var(--accent-soft);box-shadow:inset 2px 0 0 var(--accent)}
.alr.sil{opacity:.55}
.ab{flex:1;min-width:0}
.an{font-weight:600;font-size:13px;display:flex;gap:8px;align-items:center}
.as{color:var(--text-2);font-size:12.5px;margin:2px 0 6px}
.al{display:flex;gap:5px;flex-wrap:wrap}
.aside{display:flex;flex-direction:column;align-items:flex-end;font-size:12px;gap:2px;font-variant-numeric:tabular-nums}
.durs{display:flex;gap:5px;flex-wrap:wrap;margin-bottom:9px}
.durs span{padding:4px 9px;border-radius:7px;border:1px solid var(--line-strong);font-size:12px;color:var(--text-2)}
.durs span.on{background:var(--accent-soft);border-color:var(--accent-line);color:var(--accent)}
.match{display:flex;gap:5px;flex-wrap:wrap}
.add-lbl{color:var(--accent)!important;border-style:dashed!important}
.tl{position:relative;height:14px;border-radius:4px;background:var(--line)}
.tl i{position:absolute;top:0;bottom:0;background:var(--err);border-radius:3px}
.hax{display:flex;justify-content:space-between;font-size:10.5px;color:var(--text-3);margin-top:4px}
"""

page("06", "alerts", "Alerts", "Alerts", alerts_main, alerts_insp, alerts_css,
     hint=(("M", "Silence"), ("↵", "Open resource"), ("R", "Runbook")),
     note=(("Grouped by severity", [
         "<b>Critical, Warning, Info</b> as groups with counters; silenced alerts stay visible but dimmed.",
         "<b>Plain-language summary</b> under the alert name; labels as compact chips."]),
           ("From alert to cause", [
               "<b>“Open Pod”</b> jumps to the affected resource; the runbook link comes from the annotation.",
               "<b>24 h history</b> shows whether the alert is flapping or firing continuously."]),
           ("Silence in seconds", [
               "<b>Duration presets</b> including “until 9:00 tomorrow”, with pre-filled matchers.",
               "<b>Live preview</b> of how many firing alerts the silence matches before it is created."])))

# ═══════════════════════════════════════ 07 GitOps (Argo CD) ═══════════════════════════════════════


def gn(x, y, icon, kind, name, health, sync="", sel=False, w=180):
    h_cls = {"ok": "", "err": "err", "warn": "warn", "idle": "idle"}[health]
    sy = f'<span class="gsync">{ic("diff", "i s")}{sync}</span>' if sync else ""
    return f"""<div class="gnode{' sel' if sel else ''}" style="left:{x}px;top:{y}px;width:{w}px">
      <span class="gi">{ic(icon, "i s")}</span><div class="gt"><span class="gk">{kind}</span><span class="gnm mono">{name}</span></div>
      <span class="dot {h_cls}"></span>{sy}</div>"""


def edge(x1, y1, x2, y2, bad=False):
    mx = (x1 + x2) / 2
    return f'<path d="M{x1},{y1} C{mx},{y1} {mx},{y2} {x2},{y2}" class="{"bad" if bad else ""}"/>'


EDGES = [
    edge(180, 225, 205, 75), edge(180, 225, 205, 165), edge(180, 225, 205, 255), edge(180, 225, 205, 345), edge(180, 225, 205, 435),
    edge(385, 75, 410, 75), edge(590, 75, 615, 40, True), edge(590, 75, 615, 110),
    edge(385, 165, 410, 165), edge(590, 165, 615, 165),
]
graph = f"""<div class="graph">
  <svg class="edges" width="980" height="520">{''.join(EDGES)}</svg>
  {gn(10, 205, "octo", "Application", "payments-prod", "err", w=170)}
  {gn(205, 55, "layers", "Deployment", "payment-gateway", "err")}
  {gn(205, 145, "layers", "Deployment", "checkout-api", "ok")}
  {gn(205, 235, "globe", "Service", "payment-gateway", "ok")}
  {gn(205, 325, "doc", "ConfigMap", "gateway-config", "ok", "OutOfSync", True)}
  {gn(205, 415, "globe", "Ingress", "shop", "ok")}
  {gn(410, 55, "copy", "ReplicaSet", "…557f6f85b4", "err")}
  {gn(410, 145, "copy", "ReplicaSet", "…6fd79cf5d8", "ok")}
  {gn(615, 20, "box", "Pod", "…x2kq9", "err", w=150)}
  {gn(615, 90, "box", "Pod", "…p8w2n", "ok", w=150)}
  {gn(615, 145, "box", "Pod", "×3", "ok", w=150)}
</div>"""

argo_main = f"""<section class="main">
    {toolbar("payments-prod", "Argo CD · acme/deploy @ main",
             seg=[("topo", "Tree", True), ("list", "List", False), ("share", "Network", False)])}
    <div class="appbar">
      <div class="ab-s"><span class="muted">Health</span><b class="err-t"><span class="dot err"></span>Degraded</b></div>
      <div class="ab-s"><span class="muted">Sync</span><b class="warn-t">{ic("diff", "i s")}OutOfSync · 1</b></div>
      <div class="ab-s"><span class="muted">Revision</span><b class="mono" style="font-weight:500">a41c9e2 <span class="muted">“bump gateway to 2.14.1”</span></b></div>
      <span class="grow"></span>
      <span class="btn">{ic("undo", "i s")}History</span><span class="btn p">{ic("sync", "i s")}Sync…</span>
    </div>
    <div class="body" style="padding-top:0">{graph}</div>
  </section>"""

argo_insp = f"""<aside class="insp">
    <div class="ih">
      <div class="k">{ic("doc", "i s")}ConfigMap · payments<span class="x">{ic("x", "i s")}</span></div>
      <h2>gateway-config</h2>
      <div class="pills"><span class="pill n" style="color:var(--warn);background:var(--warn-soft)">{ic("diff", "i s")}OutOfSync</span><span class="pill n">Healthy</span></div>
    </div>
    <div class="tabs"><div class="tab on">Diff</div><div class="tab">Live</div><div class="tab">Desired</div><div class="tab">Events</div></div>
    <div class="ib">
      <div class="dhead"><span>Live in cluster</span><span>→</span><span>Git (main)</span></div>
      <div class="dview mono">
        <div class="dl"><span class="dn">3</span> <span>data:</span></div>
        <div class="dl"><span class="dn">4</span>   UPSTREAM_TIMEOUT: "3s"</div>
        <div class="dl del"><span class="dn">5</span>-  RETRY_BUDGET: "0.2"</div>
        <div class="dl add"><span class="dn">5</span>+  RETRY_BUDGET: "0.5"</div>
        <div class="dl add"><span class="dn">6</span>+  STRIPE_MODE: "live"</div>
        <div class="dl"><span class="dn">7</span>   LOG_LEVEL: "info"</div>
      </div>
      <div class="warnbox" style="margin:12px 0">{ic("alert", "i s")}<span>The live value was changed manually (kubectl edit, 40 min ago by <b>alex</b>). Sync will revert it.</span></div>
      <div class="grp-t">Sync options</div>
      <div class="card">
        <div class="kv"><span class="k">Scope</span><span class="v">This resource only</span></div>
        <div class="kv"><span class="k">Prune</span><span class="v"><span class="tg"></span>off</span></div>
        <div class="kv"><span class="k">Dry run</span><span class="v"><span class="tg on"></span>on</span></div>
      </div>
      <div style="display:flex;gap:8px;justify-content:flex-end"><span class="btn">Export patch</span><span class="btn p">{ic("sync", "i s")}Sync this</span></div>
    </div>
  </aside>"""

argo_css = """
.appbar{display:flex;align-items:center;gap:18px;margin:0 18px 12px;padding:10px 14px;border-radius:12px;background:var(--surface);border:1px solid var(--line)}
.ab-s{display:flex;flex-direction:column;gap:2px;font-size:11.5px}
.ab-s b{font-size:13px;display:flex;gap:6px;align-items:center;white-space:nowrap}
.graph{position:relative;flex:1;border-radius:12px;border:1px solid var(--line);
       background-image:radial-gradient(var(--line-strong) 1px,transparent 1px);background-size:18px 18px;background-color:var(--surface);overflow:hidden}
.edges{position:absolute;left:0;top:0}
.edges path{fill:none;stroke:var(--line-strong);stroke-width:1.5}
.edges path.bad{stroke:var(--err);stroke-dasharray:4 3}
.gnode{position:absolute;height:40px;border-radius:10px;background:var(--raised);border:1px solid var(--line-strong);display:flex;align-items:center;gap:8px;padding:0 10px 0 6px;box-shadow:0 2px 6px rgba(0,0,0,.18)}
.gnode .gi{width:28px;height:28px;border-radius:7px;background:var(--hover);display:grid;place-items:center;color:var(--text-2);flex:none}
.gt{display:flex;flex-direction:column;line-height:1.15;min-width:0;flex:1}
.gk{font-size:10.5px;color:var(--text-3)}
.gnm{font-size:11.5px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.gsync{position:absolute;top:-9px;right:8px;height:17px;padding:0 6px;border-radius:9px;background:var(--warn);color:#1b1c21;font-size:10px;font-weight:600;display:flex;align-items:center;gap:3px}
.gsync svg{width:10px;height:10px}
.gnode.sel{border-color:var(--accent);box-shadow:0 0 0 3px var(--accent-soft)}
.dhead{display:grid;grid-template-columns:1fr auto 1fr;gap:8px;font-size:11.5px;color:var(--text-3);padding:0 4px 6px}
.dhead span:last-child{text-align:right}
.dview{border-radius:9px;border:1px solid var(--line);background:var(--surface-2);padding:6px 0;font-size:11.5px;line-height:20px}
.dl{padding:0 10px;white-space:pre;color:var(--text-2)}
.dl .dn{display:inline-block;width:18px;color:var(--text-3)}
.dl.del{background:var(--err-soft);color:var(--err)}
.dl.add{background:var(--ok-soft);color:var(--ok)}
.tg{width:26px;height:15px;border-radius:8px;background:var(--line-strong);position:relative;display:inline-block;margin-right:4px}
.tg::after{content:"";position:absolute;left:2px;top:2px;width:11px;height:11px;border-radius:50%;background:#fff}
.tg.on{background:var(--ok)}.tg.on::after{left:13px}
"""

page("07", "gitops", "GitOps · Argo CD", "Argo CD", argo_main, argo_insp, argo_css,
     hint=(("S", "Sync"), ("D", "Diff"), ("H", "History"), ("↵", "Open resource")),
     note=(("A tree that shows problems", [
         "<b>Resource tree</b> as calm cards on a dot grid; failing paths dashed red down to the pod.",
         "<b>OutOfSync markers</b> sit directly on the node."]),
           ("Status in one line", [
               "<b>App bar</b>: health, sync, revision with commit message, last sync. The Sync button opens a dialog with options rather than syncing immediately.",
               "<b>Same pattern for Flux</b> (Kustomization → resources) and Helm."]),
           ("Explain drift", [
               "<b>Live ↔ Git diff</b> in the inspector, noting who made the manual change (from managedFields).",
               "<b>Targeted sync</b>: this resource only, dry run on by default, patch export for a PR."])))

# ═══════════════════════════════════════ 08 Helm ═══════════════════════════════════════


def hr(name, ns, chart, ver, app, rev, status, upd, when, sel=False):
    st = {"deployed": ('ok', "Deployed"), "failed": ('err', "Failed"), "pending": ('warn', "Pending-Upgrade")}[status]
    u = f'<span class="upd">{ic("arrow", "i s")}{upd}</span>' if upd else '<span class="muted">up to date</span>'
    return f"""<tr class="row{' sel' if sel else ''}">
      <td><div class="hn"><span class="hlogo">{name[0].upper()}</span><div><b>{name}</b><span class="muted">{ns}</span></div></div></td>
      <td class="mono">{chart} <span class="muted">{ver}</span></td><td class="mono muted">{app}</td><td class="r mono">{rev}</td>
      <td><span class="st {st[0]}"><span class="dot {'' if st[0]=='ok' else st[0]}"></span>{st[1]}</span></td><td>{u}</td><td class="r muted">{when}</td></tr>"""


helm_main = f"""<section class="main">
    {toolbar("Helm Releases", "6 releases · 2 updates available",
             seg=[("list", "Releases", True), ("anchor", "Charts", False), ("folder", "Repositories", False)],
             right='<span class="btn p">' + ic("plus", "i s") + 'Install…</span>')}
    <div class="filters">
      <span class="chip on">All <span class="n">6</span></span><span class="chip err"><span class="dot err"></span>Failing <span class="n">1</span></span><span class="chip">Updates <span class="n">2</span></span>
      <span class="vsep"></span><div class="q">{ic("filter", "i s")}<span>Filter…</span></div>
    </div>
    <div class="tablewrap">
      <table>
        <colgroup><col style="width:24%"><col style="width:20%"><col style="width:10%"><col style="width:6%"><col style="width:15%"><col style="width:14%"><col style="width:11%"></colgroup>
        <thead><tr><th>Release</th><th>Chart</th><th>App</th><th class="r">Rev</th><th>Status</th><th>Update</th><th class="r">Updated</th></tr></thead>
        <tbody>
          {hr("podinfo", "flux-demo", "podinfo", "6.15.0", "6.15.0", "7", "failed", "6.16.1", "12 min ago", True)}
          {hr("cert-manager", "cert-manager", "cert-manager", "v1.18.2", "v1.18.2", "3", "deployed", "v1.19.0", "9 d ago")}
          {hr("ingress-nginx", "ingress", "ingress-nginx", "4.13.1", "1.13.1", "12", "deployed", "", "21 d ago")}
          {hr("kube-prometheus", "monitoring", "kube-prometheus-stack", "77.0.1", "v0.85.0", "5", "deployed", "", "4 d ago")}
          {hr("redis", "payments", "redis", "21.2.4", "8.0.2", "2", "pending", "", "3 min ago")}
          {hr("loki", "monitoring", "loki", "6.36.0", "3.5.3", "4", "deployed", "", "30 d ago")}
        </tbody>
      </table>
    </div>
  </section>"""


def rv(n, st, when, note, cur=False):
    tone = {"failed": "err", "superseded": "idle", "deployed": "ok"}[st]
    return f"""<div class="rv{' cur' if cur else ''}"><span class="rdot {tone}"></span><div class="rb">
      <div><b>Rev {n}</b> <span class="{tone}-t" style="font-size:11.5px">{st}</span><span class="muted" style="float:right;font-size:11.5px">{when}</span></div>
      <div class="muted" style="font-size:12px">{note}</div></div></div>"""


helm_insp = f"""<aside class="insp">
    <div class="ih">
      <div class="k">{ic("anchor", "i s")}HelmRelease · flux-demo<span class="x">{ic("x", "i s")}</span></div>
      <h2 style="font-family:var(--font);font-size:15px">podinfo</h2>
      <div class="pills"><span class="pill err"><span class="dot err"></span>Upgrade failed</span><span class="pill n mono">6.15.0</span></div>
    </div>
    <div class="tabs"><div class="tab on">Revisions</div><div class="tab">Values</div><div class="tab">Manifest</div><div class="tab">Notes</div></div>
    <div class="ib">
      <div class="issue">
        <div class="h">{ic("alert", "i s")}Rev 7 failed</div>
        <pre>timed out waiting for the condition:
Deployment podinfo: 0/2 ready (ImagePullBackOff)</pre>
        <div class="b"><span class="btn">{ic("undo", "i s")}Roll back to Rev 6</span><span class="btn">View Pods</span></div>
      </div>
      <div class="grp-t">History</div>
      <div class="rvs">
        {rv(7, "failed", "12 min ago", "Upgrade · values: image.tag 6.15.0 → 6.15.0-rc1", True)}
        {rv(6, "deployed", "2 d ago", "Upgrade 6.14.2 → 6.15.0")}
        {rv(5, "superseded", "9 d ago", "values: replicaCount 1 → 2")}
        {rv(4, "superseded", "30 d ago", "Install")}
      </div>
      <div class="grp-t">Update available</div>
      <div class="card">
        <div class="kv"><span class="k">Chart</span><span class="v mono">6.15.0 → <span class="ok-t">6.16.1</span></span></div>
        <div class="kv"><span class="k">Values</span><span class="v">2 new defaults, 0 removed</span></div>
        <div class="kv"><span class="k">Managed</span><span class="v">by Flux · upgrade via Git</span></div>
      </div>
    </div>
  </aside>"""

helm_css = """
.hn{display:flex;gap:9px;align-items:center}
.hn b{display:block;font-weight:600;font-size:12.5px}
.hn span.muted{font-size:11px}
.hlogo{width:26px;height:26px;border-radius:7px;background:var(--hover);border:1px solid var(--line);display:grid;place-items:center;font-weight:700;font-size:11px;color:var(--text-2)}
.tablewrap td{height:46px}
.upd{display:inline-flex;align-items:center;gap:4px;height:20px;padding:0 7px;border-radius:10px;background:var(--accent-soft);color:var(--accent);font:11.5px var(--mono)}
.rvs{position:relative;margin:0 0 12px 4px}
.rv{display:flex;gap:10px;padding:6px 0 10px;position:relative}
.rv::before{content:"";position:absolute;left:5px;top:20px;bottom:-6px;width:1.5px;background:var(--line-strong)}
.rv:last-child::before{display:none}
.rdot{width:12px;height:12px;border-radius:50%;border:2px solid var(--surface);margin-top:3px;flex:none;z-index:1}
.rdot.ok{background:var(--ok)}.rdot.err{background:var(--err)}.rdot.idle{background:var(--idle)}
.rb{flex:1;font-size:12.5px}
.rv.cur .rb{background:var(--surface-2);border:1px solid var(--line);border-radius:8px;padding:6px 9px;margin:-6px 0 0}
"""

page("08", "helm", "Helm Releases", "Helm", helm_main, helm_insp, helm_css,
     hint=(("U", "Upgrade"), ("⇧ R", "Rollback"), ("V", "Values")),
     note=(("What needs doing?", [
         "<b>Update column</b> shows available chart versions right in the list; “Updates” filter chip.",
         "<b>Failed and stuck releases</b> (Pending-Upgrade) are colored, with a counter."]),
           ("Revisions as a timeline", [
               "<b>History</b> with status and a short description of each change (which values changed).",
               "<b>Rollback</b> to the last working revision straight from the issue card."]),
           ("Works with GitOps", [
               "<b>“Managed by Flux”</b>: upgrades are proposed as a Git change instead of run directly with Helm.",
               "<b>Values, Manifest and Notes tabs</b> use the same inspector pattern as every other resource."])))

# ═══════════════════════════════════════ 09 Network Topology ═══════════════════════════════════════


def nn(x, y, name, sub, tone="", sel=False):
    return f"""<div class="nn{' sel' if sel else ''}" style="left:{x}px;top:{y}px"><span class="dot {tone}"></span><div><b class="mono">{name}</b><span>{sub}</span></div></div>"""


def fl(x1, y1, x2, y2, w, kind="", label=""):
    mx = (x1 + x2) / 2
    lab = f'<text x="{mx}" y="{(y1+y2)/2 - 6}" class="fl-t {kind}">{label}</text>' if label else ""
    return f'<path d="M{x1},{y1} C{mx},{y1} {mx},{y2} {x2},{y2}" class="{kind}" stroke-width="{w}" marker-end="url(#ah{kind})"/>{lab}'


net_svg = f"""<svg class="flows" width="830" height="520">
  <defs>
    <marker id="ah" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto"><path d="M0,0 L10,5 L0,10 z" fill="var(--text-3)"/></marker>
    <marker id="ahdrop" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto"><path d="M0,0 L10,5 L0,10 z" fill="var(--err)"/></marker>
    <marker id="ahsel" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto"><path d="M0,0 L10,5 L0,10 z" fill="var(--accent)"/></marker>
  </defs>
  {fl(166, 152, 213, 152, 4)}
  {fl(365, 147, 438, 97, 3, "sel", "212/s · 23 %")}
  {fl(365, 157, 438, 247, 2)}
  {fl(365, 165, 438, 397, 1.5)}
  {fl(590, 247, 658, 342, 1.5)}
</svg>"""

net_main = f"""<section class="main">
    {toolbar("Network Flows", "Cilium Hubble · payments · last 5 min",
             seg=[("list", "Table", False), ("topo", "Topology", True)])}
    <div class="filters">
      <span class="chip on">All verdicts</span><span class="chip err"><span class="dot err"></span>Dropped <span class="n">86</span></span><span class="chip">Cross-namespace only</span>
      <span class="vsep"></span><div class="q">{ic("filter", "i s")}<span class="tok"><i>ns</i> payments</span><span style="margin-left:4px">port:, verdict:, l7:</span></div>
      <span class="live"><span class="dot"></span>Live</span>
    </div>
    <div class="body" style="padding-top:0">
      <div class="netc">
        <div class="nsbox" style="left:195px;top:40px;width:420px;height:400px"><span>payments</span></div>
        <div class="nsbox ext" style="left:640px;top:290px;width:176px;height:110px"><span>external</span></div>
        {net_svg}
        {nn(16, 130, "ingress-nginx", "ingress · 3 pods")}
        {nn(215, 130, "checkout-api", "3 pods · HTTP")}
        {nn(440, 75, "payment-gateway", "1 pod · :8443", "err", True)}
        {nn(440, 225, "ledger-writer", "2 pods · gRPC")}
        {nn(440, 375, "redis", "1 pod · :6379")}
        {nn(660, 320, "api.stripe.com", "443 · FQDN", "")}
        <div class="legend"><span><i></i>allowed</span><span><i class="d"></i>dropped</span><span>line width = flows/s</span></div>
      </div>
    </div>
  </section>"""

net_insp = f"""<aside class="insp">
    <div class="ih">
      <div class="k">{ic("share", "i s")}Connection<span class="x">{ic("x", "i s")}</span></div>
      <h2 style="font-size:13px">checkout-api → payment-gateway:8443</h2>
      <div class="pills"><span class="pill err">23 % dropped</span><span class="pill n">TCP · HTTP/2</span></div>
    </div>
    <div class="ib">
      <div class="stats">
        <div><b>212</b><span>flows/s</span></div><div><b class="err-t">49</b><span>dropped/s</span></div><div><b>182 ms</b><span>p95</span></div>
      </div>
      <div class="issue" style="margin-top:12px">
        <div class="h">{ic("shield", "i s")}Dropped by NetworkPolicy</div>
        <p>Only pods with <span class="mono">tier=frontend</span> may reach :8443. The new pod <span class="mono">checkout-api-…lwd4f</span> doesn’t have that label.</p>
        <div class="b"><span class="btn">Open Policy</span><span class="btn">Pod Labels</span></div>
      </div>
      <div class="grp-t">Sample flows</div>
      <div class="card flows-t mono">
        <div class="fr"><span class="muted">09:51:03</span><span>…lwd4f → …x2kq9</span><span class="err-t">DROPPED</span></div>
        <div class="fr"><span class="muted">09:51:03</span><span>…g7tmp → …x2kq9</span><span class="ok-t">FORWARDED</span></div>
        <div class="fr"><span class="muted">09:51:02</span><span>…lwd4f → …x2kq9</span><span class="err-t">DROPPED</span></div>
        <div class="fr"><span class="muted">09:51:02</span><span>…mjwcn → …x2kq9</span><span class="ok-t">FORWARDED</span></div>
      </div>
      <div class="grp-t">Policies on this path</div>
      <div class="card">
        <div class="kv"><span class="k">Ingress</span><span class="v"><a>payments/default-deny</a></span></div>
        <div class="kv"><span class="k">Ingress</span><span class="v"><a>payments/gateway-from-frontend</a></span></div>
      </div>
    </div>
  </aside>"""

net_css = """
.netc{position:relative;flex:1;border-radius:12px;border:1px solid var(--line);background:var(--surface);overflow:hidden;
      background-image:radial-gradient(var(--line) 1px,transparent 1px);background-size:18px 18px}
.nsbox{position:absolute;border:1px dashed var(--line-strong);border-radius:14px;background:rgba(139,140,255,.035)}
.nsbox span{position:absolute;top:-9px;left:12px;font-size:11px;color:var(--text-3);background:var(--surface);padding:0 6px}
.nsbox.ext{background:transparent}
.flows{position:absolute;left:0;top:0}
.flows path{fill:none;stroke:var(--text-3);opacity:.7}
.flows path.drop{stroke:var(--err);stroke-dasharray:5 4;opacity:1}
.flows path.sel{stroke:var(--accent);opacity:1}
.fl-t{font:11px var(--font);fill:var(--accent);text-anchor:middle}
.nn{position:absolute;height:44px;min-width:150px;border-radius:11px;background:var(--raised);border:1px solid var(--line-strong);display:flex;align-items:center;gap:9px;padding:0 12px;box-shadow:0 2px 8px rgba(0,0,0,.2)}
.nn b{display:block;font-size:12px;font-weight:600}
.nn span:not(.dot){font-size:11px;color:var(--text-3)}
.nn.sel{border-color:var(--err);box-shadow:0 0 0 3px var(--err-soft)}
.legend{position:absolute;left:14px;bottom:12px;display:flex;gap:14px;font-size:11.5px;color:var(--text-3)}
.legend span{display:flex;gap:6px;align-items:center}
.legend i{width:18px;height:0;border-top:2px solid var(--text-3)}
.legend i.d{border-top:2px dashed var(--err)}
.stats{display:grid;grid-template-columns:repeat(3,1fr);gap:8px}
.stats div{background:var(--surface-2);border:1px solid var(--line);border-radius:10px;padding:9px 10px}
.stats b{display:block;font-size:17px;font-weight:600;font-variant-numeric:tabular-nums}
.stats span{font-size:11px;color:var(--text-3)}
.flows-t .fr{display:grid;grid-template-columns:62px 1fr auto;gap:8px;padding:6px 11px;border-bottom:1px solid var(--line);font-size:11px}
.flows-t .fr:last-child{border-bottom:0}
"""

page("09", "network", "Network Topology", "Network Flows", net_main, net_insp, net_css,
     hint=(("T", "Table/Topology"), ("D", "Dropped only"), ("↵", "Open workload")),
     note=(("A readable topology", [
         "<b>Namespaces as frames</b>, workloads (not individual pods) as nodes, line width = flows/s.",
         "<b>Dropped connections</b> dashed red; external destinations (FQDN) in their own area."]),
           ("Why is it dropped?", [
               "<b>Connection inspector</b> with rate, drop share, latency and the policy doing the dropping, with the reason.",
               "<b>Sample flows</b> show which pod is affected (here: a new pod without the label)."]),
           ("One data model, three backends", [
               "<b>Same view</b> for Hubble, NetObserv and Calico Whisker; the source is shown in the subtitle.",
               "<b>Table ↔ Topology switch</b> keeps filters and selection."])))

# ═══════════════════════════════════════ 10 Cluster & Kubeconfig ═══════════════════════════════════════


def cc(abbr, color, name, sub, status, tone, env="", sel=False):
    envb = f'<span class="envb {env.lower()}">{env}</span>' if env else ""
    return f"""<div class="cc{' sel' if sel else ''}">
      <div class="cct"><span class="cav" style="background:{color}">{abbr}</span>{envb}</div>
      <b>{name}</b><span class="muted">{sub}</span>
      <div class="ccs"><span class="dot {tone}"></span>{status}</div></div>"""


cl_main = f"""<section class="main">
    {toolbar("Clusters", "5 contexts from 2 kubeconfig files",
             right='<span class="btn">' + ic("folder", "i s") + 'Add Kubeconfig…</span><span class="btn p">' + ic("plus", "i s") + 'Connect Cluster</span>')}
    <div class="body">
      <div class="ccgrid">
        {cc("KD", "linear-gradient(135deg,#8b8cff,#5b5df0)", "kind-kubyl-dev", "kind · v1.37.0 · local", "Connected · 6 ms", "", "Dev")}
        {cc("PE", "#e5622a", "prod-eu-west-1", "EKS · v1.36.4 · eu-west-1", "Connected · 38 ms", "", "Prod", True)}
        {cc("GA", "#3a9d8f", "gke-analytics", "GKE · v1.36.2 · europe-west3", "Connected · 22 ms", "", "Staging")}
        {cc("PO", "#8a63d2", "platform-onprem", "OpenShift 4.19 · OIDC", "Sign-in required", "warn")}
        {cc("HK", "#6b6e7c", "homelab-k3s", "k3s · 192.168.1.20", "Unreachable", "err")}
        <div class="cc add">{ic("plus")}<span>Connect Cluster</span><span class="muted" style="font-size:11.5px">EKS, GKE, AKS, file or token</span></div>
      </div>
      <div class="panel">
        <div class="ph">Kubeconfig sources<span class="r">Kubyl merges files and only writes them when you save</span></div>
        <div class="src"><span class="mono">~/.kube/config</span><span class="muted">3 contexts · 3 clusters · 3 users</span><span class="ok-t" style="margin-left:auto">watched</span></div>
        <div class="src"><span class="mono">~/work/eks/prod.yaml</span><span class="muted">2 contexts · exec: aws</span><span class="ok-t" style="margin-left:auto">watched</span></div>
      </div>
    </div>
  </section>"""

cl_insp = f"""<aside class="insp">
    <div class="ih">
      <div class="k">{ic("srv", "i s")}Context<span class="x">{ic("x", "i s")}</span></div>
      <h2 style="font-family:var(--font);font-size:15px">prod-eu-west-1</h2>
      <div class="pills"><span class="pill n" style="color:var(--prod);background:rgba(255,138,76,.12)">Production</span><span class="pill n">EKS</span></div>
    </div>
    <div class="tabs"><div class="tab on">General</div><div class="tab">Auth</div><div class="tab">YAML</div></div>
    <div class="ib">
      <div class="grp-t">Appearance</div>
      <div class="card">
        <div class="kv"><span class="k">Name</span><span class="v">prod-eu-west-1</span></div>
        <div class="kv"><span class="k">Color</span><span class="v"><span class="cdot" style="background:#e5622a;box-shadow:0 0 0 2px var(--surface-2),0 0 0 3.5px #e5622a"></span><span class="cdot" style="background:#8b8cff"></span><span class="cdot" style="background:#3a9d8f"></span><span class="cdot" style="background:#8a63d2"></span><span class="cdot" style="background:#6b6e7c"></span></span></div>
        <div class="kv"><span class="k">Env</span><span class="v"><span class="mini-seg"><div>Dev</div><div>Staging</div><div class="on">Prod</div></span></span></div>
      </div>
      <div class="grp-t">Production safeguards</div>
      <div class="card">
        <div class="kv"><span class="k" style="width:auto;flex:1">Confirm delete &amp; scale</span><span class="v"><span class="tg on"></span></span></div>
        <div class="kv"><span class="k" style="width:auto;flex:1">Read-only by default</span><span class="v"><span class="tg"></span></span></div>
        <div class="kv"><span class="k" style="width:auto;flex:1">Ask before shell access</span><span class="v"><span class="tg on"></span></span></div>
      </div>
      <div class="grp-t">Connection test</div>
      <div class="card">
        <div class="step"><span class="ci ok">✓</span>DNS &amp; TLS<span class="muted">eks.amazonaws.com · 31 ms</span></div>
        <div class="step"><span class="ci ok">✓</span>Authentication<span class="muted">exec: aws eks get-token</span></div>
        <div class="step"><span class="ci ok">✓</span>API server<span class="muted">v1.36.4</span></div>
        <div class="step"><span class="ci warn">!</span>Permissions<span class="muted">nodes: list denied</span></div>
      </div>
      <div style="display:flex;gap:8px;justify-content:flex-end"><span class="btn">Test again</span><span class="btn p">Save</span></div>
    </div>
  </aside>"""

cl_css = """
.ccgrid{display:grid;grid-template-columns:repeat(3,1fr);gap:12px}
.cc{background:var(--surface);border:1px solid var(--line);border-radius:12px;padding:12px 14px;display:flex;flex-direction:column;gap:2px;min-height:118px}
.cc.sel{border-color:var(--accent);box-shadow:0 0 0 3px var(--accent-soft)}
.cct{display:flex;justify-content:space-between;align-items:flex-start;margin-bottom:8px}
.cav{width:30px;height:30px;border-radius:8px;display:grid;place-items:center;font-weight:700;font-size:11px;color:#fff}
.envb{font-size:10px;font-weight:700;letter-spacing:.04em;text-transform:uppercase;padding:2px 7px;border-radius:5px;background:var(--hover);color:var(--text-2)}
.envb.prod{background:rgba(255,138,76,.14);color:var(--prod)}
.envb.staging{background:var(--warn-soft);color:var(--warn)}
.cc b{font-size:13.5px}
.cc .muted{font-size:12px}
.ccs{margin-top:auto;padding-top:8px;display:flex;gap:6px;align-items:center;font-size:12px;color:var(--text-2)}
.cc.add{border-style:dashed;align-items:center;justify-content:center;color:var(--text-2);gap:4px;background:transparent}
.src{display:flex;gap:12px;align-items:center;padding:11px 14px;border-bottom:1px solid var(--line);font-size:12.5px}
.src:last-child{border-bottom:0}
.cdot{width:16px;height:16px;border-radius:50%;display:inline-block;margin-right:6px}
.tg{width:26px;height:15px;border-radius:8px;background:var(--line-strong);position:relative;display:inline-block}
.tg::after{content:"";position:absolute;left:2px;top:2px;width:11px;height:11px;border-radius:50%;background:#fff}
.tg.on{background:var(--ok)}.tg.on::after{left:13px}
.step{display:flex;gap:9px;align-items:center;padding:8px 11px;border-bottom:1px solid var(--line);font-size:12.5px}
.step:last-child{border-bottom:0}
.step .muted{margin-left:auto;font-size:11.5px}
.ci{width:20px;height:20px;border-radius:50%;display:grid;place-items:center;font-size:10.5px;font-weight:700;flex:none}
.ci.ok{background:var(--ok-soft);color:var(--ok)}.ci.warn{background:var(--warn-soft);color:var(--warn)}
"""

page("10", "clusters", "Clusters & Kubeconfig", None, cl_main, cl_insp, cl_css,
     hint=(("⌘ N", "Connect cluster"), ("⌘ S", "Save"), ("T", "Test")),
     note=(("Clusters as cards", [
         "<b>All contexts at a glance</b>: provider, version, latency and state (connected, sign-in required, unreachable).",
         "<b>Transparent kubeconfig sources</b>: Kubyl merges them, watches for changes and only writes on save."]),
           ("Production is different", [
               "<b>Color and environment</b> per context; prod turns the scope card and badges orange.",
               "<b>Safeguards</b>: confirmation for destructive actions, optional read-only mode, shell on request."]),
           ("Understand the connection", [
               "<b>Step-by-step test</b> (DNS/TLS, authentication, API, permissions), so a failure points at the exact step.",
               "<b>Missing RBAC permissions</b> are named; the app hides areas the user cannot read."])))

# ═══════════════════════════════════════ write ═══════════════════════════════════════
for p in PAGES:
    html = PAGE.format(num=p["num"], name=p["name"], css=CSS, shared=SHARED_CSS, page_css=p["page_css"],
                       symbols=SYMBOLS, extra_symbols=EXTRA_SYMBOLS, sidebar=sidebar(p["active"]),
                       main=p["main"], insp=p["insp"], hints=p["hints"], overlay=p["overlay"],
                       notes=p["notes"], win_cls=p["win_cls"])
    with open(os.path.join(HERE, f'{p["num"]}-{p["slug"]}.html'), "w", encoding="utf-8") as f:
        f.write(html)

# index
ALL = [("01", "pods", "Pods with Inspector")] + [(p["num"], p["slug"], p["name"]) for p in PAGES]
tiles = "".join(
    f'<a href="{n}-{s}.html"><img src="png/{n}-{s}.png" loading="lazy"><span><b>{n}</b> {t}</span></a>' for n, s, t in ALL)
index = f"""<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><title>Kubyl mockups</title>
<style>
body{{margin:0;padding:40px;background:#0d0e12;color:#ececf1;font:14px -apple-system,BlinkMacSystemFont,"SF Pro Text","IBM Plex Sans",sans-serif}}
h1{{font-size:22px;margin:0 0 4px}} p{{color:#a4a6b3;margin:0 0 28px}}
.g{{display:grid;grid-template-columns:repeat(auto-fill,minmax(420px,1fr));gap:22px}}
a{{color:inherit;text-decoration:none;background:#17181c;border:1px solid rgba(255,255,255,.08);border-radius:12px;overflow:hidden;display:flex;flex-direction:column}}
a:hover{{border-color:#8b8cff}}
img{{width:100%;display:block;aspect-ratio:1440/900;object-fit:cover;object-position:top}}
span{{padding:10px 14px;color:#a4a6b3}} b{{color:#8b8cff;margin-right:6px}}
</style></head><body>
<h1>Kubyl mockups</h1><p>10 screens · Graphite + Indigo · every screen has a light/dark toggle in the top right</p>
<div class="g">{tiles}</div></body></html>"""
with open(os.path.join(HERE, "index.html"), "w", encoding="utf-8") as f:
    f.write(index)

print("built", len(PAGES) + 1, "screens + index.html")
