//! `meas report`: a run as one HTML page (no outside files), its lines in
//! the history (`metrics/meas/history.csv`), the comparison with the last
//! accepted run and the limits of `budgets.toml` `[audio]` / `[battery]`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::analyse::Curve;
use super::record::{Outcome, Step};

pub const HISTORY: &str = "date,run,build,plan,step,figure,channel,value,unit,limited,accepted";

/// One number of a run, of either kind.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub step: String,
    pub figure: String,
    pub channel: String,
    pub value: f64,
    pub unit: String,
    pub limited: bool,
    pub battery: bool,
}

/// Commas and line ends out of the owner's words: the history is plain CSV.
fn word(s: &str) -> String {
    s.replace([',', '\n', '\r', '"'], " ").split_whitespace().collect::<Vec<_>>().join(" ")
}

#[must_use]
pub fn lines(o: &Outcome) -> Vec<Line> {
    let mut v = Vec::new();
    for s in &o.steps {
        for f in &s.figures {
            v.push(Line {
                step: s.name.clone(),
                figure: f.name.clone(),
                channel: f.channel.clone(),
                value: f.value,
                unit: f.unit.clone(),
                limited: f.limited,
                battery: false,
            });
        }
        let Some(u) = &s.used else { continue };
        let mut put = |n: &str, value: Option<f64>, unit: &str| {
            if let Some(value) = value {
                v.push(Line {
                    step: s.name.clone(),
                    figure: n.into(),
                    channel: String::new(),
                    value,
                    unit: unit.into(),
                    limited: false,
                    battery: true,
                });
            }
        };
        put("voltage falls", u.mv_per_h, "mV/h");
        put("current (estimate)", u.milliamps, "mA");
        put("runtime (estimate)", u.hours, "h");
        put("processor idle", Some(u.idle), "%");
        put("decoding", Some(u.decode), "%");
        put("code page loads", Some(u.loads_per_s), "/s");
        put("card access", Some(u.card_per_min), "/min");
        put("underruns", Some(f64::from(u.underruns)), "");
        put("corrupt frames", Some(f64::from(u.corrupt)), "");
        put("least audio in hand", u.headroom.map(f64::from), "frames");
    }
    v
}

/// What the history says about the last accepted run of the same plan.
#[must_use]
pub fn accepted(history: &str, plan: &str) -> BTreeMap<(String, String, String), f64> {
    let rows: Vec<Vec<&str>> = history.lines().skip(1).map(|l| l.split(',').collect()).collect();
    let good = |r: &Vec<&str>| r.len() == 11 && r[3] == word(plan) && r[10] == "yes";
    let Some(last) = rows.iter().rfind(|r| good(r)).map(|r| (r[0].to_string(), r[1].to_string())) else {
        return BTreeMap::new();
    };
    rows.iter()
        .filter(|r| good(r) && r[0] == last.0 && r[1] == last.1)
        .filter_map(|r| Some(((r[4].into(), r[5].into(), r[6].into()), r[7].parse().ok()?)))
        .collect()
}

#[must_use]
pub fn history_rows(o: &Outcome, accept: bool) -> Vec<String> {
    lines(o)
        .iter()
        .map(|l| {
            format!(
                "{},{},{},{},{},{},{},{:.4},{},{},{}",
                word(&o.date),
                o.run,
                word(&o.build),
                word(&o.title),
                word(&l.step),
                word(&l.figure),
                l.channel,
                l.value,
                l.unit,
                if l.limited { "yes" } else { "" },
                if accept { "yes" } else { "" }
            )
        })
        .collect()
}

/// A limit: `"step/figure" = { min = …, max = … }`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Limit {
    pub min: Option<f64>,
    pub max: Option<f64>,
}

/// `[audio]` and `[battery]` of `budgets.toml`.
pub fn limits(budgets: &str) -> Result<[BTreeMap<String, Limit>; 2]> {
    let t: toml::Table = toml::from_str(budgets)?;
    let mut out = [BTreeMap::new(), BTreeMap::new()];
    for (o, name) in out.iter_mut().zip(["audio", "battery"]) {
        let Some(t) = t.get(name) else { continue };
        for (k, v) in t.as_table().with_context(|| format!("[{name}]"))? {
            let bad = || format!("[{name}] `{k}`: `\"STEP/FIGURE\" = {{ min = N, max = N }}`");
            let v = v.as_table().with_context(bad)?;
            if !k.contains('/') || v.is_empty() || v.keys().any(|k| k != "min" && k != "max") {
                bail!(bad());
            }
            let n = |k: &str| -> Result<Option<f64>> {
                v.get(k)
                    .map(|x| x.as_float().or(x.as_integer().map(|i| i as f64)).with_context(bad))
                    .transpose()
            };
            o.insert(k.clone(), Limit { min: n("min")?, max: n("max")? });
        }
    }
    Ok(out)
}

/// Findings: limits broken, limits whose figure the run does not have.
#[must_use]
pub fn findings(o: &Outcome, limits: &[BTreeMap<String, Limit>; 2]) -> Vec<String> {
    let v = lines(o);
    let mut out = Vec::new();
    for (battery, l) in [(false, &limits[0]), (true, &limits[1])] {
        for (k, m) in l {
            // A limit of another plan's step is not this run's matter.
            let Some((step, figure)) = k.split_once('/') else { continue };
            let Some(s) = o.steps.iter().find(|s| s.name == step) else { continue };
            let mut any = false;
            for f in v.iter().filter(|f| f.battery == battery && f.step == s.name && f.figure == figure) {
                any = true;
                if m.max.is_some_and(|m| f.value > m) || m.min.is_some_and(|m| f.value < m) {
                    let limit =
                        [m.min.map(|m| format!("at least {m}")), m.max.map(|m| format!("at most {m}"))];
                    let limit: Vec<String> = limit.into_iter().flatten().collect();
                    out.push(format!(
                        "{k} {}: {:.2} {}, allowed {}",
                        f.channel,
                        f.value,
                        f.unit,
                        limit.join(", ")
                    ));
                }
            }
            if !any {
                out.push(format!("{k}: this run has no such figure"));
            }
        }
    }
    out
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Round steps for an axis from `a` to `b`, about `n`.
fn ticks(a: f64, b: f64, n: f64) -> Vec<f64> {
    let raw = ((b - a) / n).max(1e-9);
    let p = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 5.0, 10.0].iter().map(|m| m * p).find(|s| *s >= raw).unwrap_or(raw);
    let from = (a / step).ceil() as i64;
    (from..=(b / step + 1e-6).floor() as i64).map(|i| i as f64 * step).collect()
}

fn short(v: f64) -> String {
    let s = format!("{:.2}", if v.abs() < 1e-9 { 0.0 } else { v });
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// A frequency on an axis.
fn hertz(v: f64) -> String {
    if v >= 1000.0 { format!("{}k", short(v / 1000.0)) } else { short(v) }
}

/// One line chart, one axis; `marks`: named moments (steps of the run).
fn chart(title: &str, curves: &[Curve], least: f64, marks: &[(f64, String)]) -> String {
    const W: f64 = 760.0;
    const H: f64 = 260.0;
    let (l, r, t, b) = (56.0, if curves.len() > 1 { 42.0 } else { 14.0 }, 22.0, 40.0);
    let all = || curves.iter().flat_map(|c| c.points.iter().copied());
    let Some(c0) = curves.first().filter(|_| all().count() > 1) else { return String::new() };
    let range = |f: fn(&(f64, f64)) -> f64| {
        all().map(|p| f(&p)).fold((f64::MAX, f64::MIN), |(a, b), v| (a.min(v), b.max(v)))
    };
    let ((x0, x1), (mut y0, mut y1)) = (range(|p| p.0), range(|p| p.1));
    // A flat curve is drawn flat: never less than `least` from top to foot.
    let mid = f64::midpoint(y0, y1);
    let half = ((y1 - y0) * 0.55).max(least / 2.0);
    (y0, y1) = (mid - half, mid + half);
    let lx = |x: f64| if c0.log_x { x.max(1e-9).log10() } else { x };
    let px = |x: f64| l + (lx(x) - lx(x0)) / (lx(x1) - lx(x0)).max(1e-9) * (W - l - r);
    let py = |y: f64| t + (y1 - y) / (y1 - y0) * (H - t - b);
    let mut s = String::from("<figure class=\"chart\">");
    let _ = write!(s, "<figcaption>{}, {}", esc(title), esc(&c0.y));
    if curves.len() > 1 {
        s += "<span class=\"legend\">";
        for (i, c) in curves.iter().enumerate() {
            let _ = write!(s, "<span><i class=\"k{i}\"></i>{}</span>", esc(side(c)));
        }
        s += "</span>";
    }
    s += "</figcaption>";
    let data: Vec<String> = curves
        .iter()
        .map(|c| {
            let p: Vec<String> = c
                .points
                .iter()
                .map(|p| format!("[{:.1},{:.1},{:.5},{:.3}]", px(p.0), py(p.1), p.0, p.1))
                .collect();
            format!("[{}]", p.join(","))
        })
        .collect();
    let names: Vec<&str> = curves.iter().map(side).collect();
    let _ = write!(
        s,
        "<svg viewBox=\"0 0 {W} {H}\" role=\"img\" aria-label=\"{}\" tabindex=\"0\" data-x=\"{}\" data-y=\"{}\" \
         data-names=\"{}\" data-p=\"[{}]\">",
        esc(title),
        esc(&c0.x),
        esc(&c0.y),
        esc(&names.join("|")),
        data.join(",")
    );
    for v in ticks(y0, y1, 5.0) {
        let y = py(v);
        let _ = write!(
            s,
            "<line class=\"grid\" x1=\"{l}\" x2=\"{}\" y1=\"{y:.1}\" y2=\"{y:.1}\"/><text x=\"{}\" y=\"{:.1}\" \
             text-anchor=\"end\">{}</text>",
            W - r,
            l - 6.0,
            y + 4.0,
            short(v)
        );
    }
    let xs = if c0.log_x {
        [20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10_000.0, 20_000.0]
            .into_iter()
            .filter(|v| (x0 * 0.999..=x1 * 1.001).contains(v))
            .collect()
    } else {
        ticks(x0, x1, 8.0)
    };
    for v in xs {
        let _ = write!(
            s,
            "<text x=\"{:.1}\" y=\"{}\" text-anchor=\"middle\">{}</text>",
            px(v),
            H - b + 17.0,
            if c0.log_x { hertz(v) } else { short(v) }
        );
    }
    // Names of moments only where they have room.
    let mut free = l;
    for (x, name) in marks.iter().filter(|m| (x0..=x1).contains(&m.0)) {
        let x = px(*x);
        let _ = write!(s, "<line class=\"mark\" x1=\"{x:.1}\" x2=\"{x:.1}\" y1=\"{t}\" y2=\"{}\"/>", H - b);
        let w = 6.2 * name.chars().count() as f64;
        if x + 3.0 >= free && x + w < W {
            let _ = write!(s, "<text x=\"{:.1}\" y=\"{}\">{}</text>", x + 3.0, t - 8.0, esc(name));
            free = x + w + 8.0;
        }
    }
    let _ = write!(
        s,
        "<text x=\"{:.1}\" y=\"{}\" text-anchor=\"middle\">{}</text>",
        f64::midpoint(l, W - r),
        H - 6.0,
        esc(&c0.x)
    );
    let mut ends: Vec<f64> = Vec::new();
    for (i, c) in curves.iter().enumerate() {
        let p: Vec<String> = c.points.iter().map(|p| format!("{:.1},{:.1}", px(p.0), py(p.1))).collect();
        let _ = write!(s, "<polyline class=\"l{i}\" points=\"{}\"/>", p.join(" "));
        if c.points.len() < 12 {
            for p in &c.points {
                let _ =
                    write!(s, "<circle class=\"d{i}\" cx=\"{:.1}\" cy=\"{:.1}\" r=\"4\"/>", px(p.0), py(p.1));
            }
        }
        // The name at the line's end, unless another one is there already.
        if curves.len() > 1
            && let Some(p) = c.points.last()
            && ends.iter().all(|e| (e - py(p.1)).abs() > 13.0)
        {
            ends.push(py(p.1));
            let both =
                curves.iter().all(|d| d.points.last().is_some_and(|q| (py(q.1) - py(p.1)).abs() <= 13.0));
            let name = if both { "Both".to_string() } else { side(c).to_string() };
            let _ = write!(s, "<text x=\"{}\" y=\"{:.1}\">{}</text>", W - r + 5.0, py(p.1) + 4.0, esc(&name));
        }
    }
    s += "<g class=\"at\"></g></svg><details><summary>Table</summary><table><tr>";
    let _ = write!(s, "<th>{}</th>", esc(&c0.x));
    for c in curves {
        let _ = write!(s, "<th>{} {}</th>", esc(side(c)), esc(&c.y));
    }
    s += "</tr>";
    let every = c0.points.len().div_ceil(40).max(1);
    for (i, p) in c0.points.iter().enumerate().step_by(every) {
        let _ = write!(s, "<tr><td>{}</td>", short(p.0));
        for c in curves {
            let _ =
                write!(s, "<td>{}</td>", c.points.get(i).map_or(String::new(), |p| format!("{:.2}", p.1)));
        }
        s += "</tr>";
    }
    s += "</table></details></figure>";
    s
}

fn side(c: &Curve) -> &str {
    match c.name.rsplit(' ').next() {
        Some("L") => "Left",
        Some("R") => "Right",
        _ => &c.name,
    }
}

const STYLE: &str = r#"
:root{color-scheme:light dark;--bg:#fff;--ink:#191919;--ink2:#666;--grid:#e7e7e7;--s0:#257de0;--s1:#f47230;--line:#bbb}
@media(prefers-color-scheme:dark){:root{--bg:#191919;--ink:#efefef;--ink2:#9c9c9c;--grid:#303030;--s0:#338ced;--s1:#e76624;--line:#555}}
body{background:var(--bg);color:var(--ink);font:15px/1.5 system-ui,sans-serif;max-width:800px;margin:2em auto;padding:0 1em}
h1{font-size:1.5em}h2{font-size:1.15em;margin-top:2.2em;border-top:1px solid var(--grid);padding-top:1em}
table{border-collapse:collapse;font-variant-numeric:tabular-nums;font-size:.9em}
th,td{padding:.2em .9em .2em 0;text-align:right;border-bottom:1px solid var(--grid)}
th{color:var(--ink2);font-weight:500}th:first-child,td:first-child{text-align:left}
.wide{overflow-x:auto}.dim,summary,figcaption{color:var(--ink2)}figure{margin:1.2em 0}figcaption{display:flex;justify-content:space-between}
.legend span{margin-left:1em}.legend i{display:inline-block;width:14px;height:3px;border-radius:2px;margin-right:.4em;vertical-align:middle}
.k0{background:var(--s0)}.k1{background:var(--s1)}
svg{width:100%;height:auto;display:block}svg text{fill:var(--ink2);font-size:11.5px}
.grid{stroke:var(--grid)}.mark{stroke:var(--line);stroke-dasharray:2 3}polyline{fill:none;stroke-width:2;stroke-linejoin:round}
.l0{stroke:var(--s0)}.l1{stroke:var(--s1)}circle{stroke:var(--bg);stroke-width:2}.d0{fill:var(--s0)}.d1{fill:var(--s1)}
.at line{stroke:var(--ink2)}.at rect{fill:var(--bg);stroke:var(--line)}.at text{fill:var(--ink)}
.finding{border-left:3px solid var(--ink);padding-left:.8em}
"#;

/// Crosshair and values at the point nearest to the pointer (or the arrow
/// keys).
const SCRIPT: &str = r#"
for(const s of document.querySelectorAll('.chart svg')){const P=JSON.parse(s.dataset.p),n=s.dataset.names.split('|'),g=s.querySelector('.at');let i=-1;
const f=v=>Math.abs(v)>=100?v.toFixed(0):v.toFixed(2);
const show=()=>{const p=P[0][i];if(!p){g.innerHTML='';return}
const t=[f(p[2])+' '+s.dataset.x,...P.map((c,k)=>(P.length>1?n[k]+' ':'')+(c[i]?c[i][3].toFixed(2):'–')+' '+s.dataset.y)];
const w=Math.max(...t.map(x=>x.length))*6.6+14,x=p[0]+w+12>760?p[0]-w-8:p[0]+8;
g.innerHTML=`<line x1="${p[0]}" x2="${p[0]}" y1="22" y2="220"/><rect x="${x}" y="26" width="${w}" height="${t.length*16+8}" rx="4"/>`+P.map((c,k)=>c[i]?`<circle class="d${k}" cx="${c[i][0]}" cy="${c[i][1]}" r="4"/>`:'').join('');
t.forEach((v,k)=>{const e=document.createElementNS('http://www.w3.org/2000/svg','text');e.setAttribute('x',x+7);e.setAttribute('y',43+16*k);e.textContent=v;g.append(e)})};
s.addEventListener('pointermove',e=>{const b=s.getBoundingClientRect(),x=(e.clientX-b.left)/b.width*760;i=P[0].reduce((m,p,k)=>Math.abs(p[0]-x)<Math.abs(P[0][m][0]-x)?k:m,0);show()});
s.addEventListener('pointerleave',()=>{i=-1;show()});s.addEventListener('blur',()=>{i=-1;show()});
s.addEventListener('keydown',e=>{const d={ArrowRight:1,ArrowLeft:-1}[e.key];if(d){i=Math.max(0,Math.min(P[0].length-1,i+d));show();e.preventDefault()}})}
"#;

/// The page. `before`: [`accepted`]; `other`: another run or player beside
/// this one.
#[must_use]
pub fn html(o: &Outcome, found: &[String], before: &BTreeMap<(String, String, String), f64>) -> String {
    let mut s = String::from("<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">");
    s += "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">";
    let _ = write!(s, "<title>Run {}: {}</title><style>{STYLE}</style>", o.run, esc(&o.title));
    let _ = write!(
        s,
        "<h1>{}</h1><p class=\"dim\">Run {}, {}. Firmware {}. Recording chain: {}.</p>",
        esc(&o.title),
        o.run,
        esc(&o.date),
        esc(&o.build),
        esc(&o.chain)
    );
    match o.end.as_deref() {
        Some("done") => s += "<p>The run was completed.</p>",
        Some(e) => {
            let _ = write!(s, "<p class=\"finding\">The run ended early: {}.</p>", esc(e));
        }
        None => {
            let _ = write!(
                s,
                "<p class=\"finding\">Incomplete: the run was cut off. The player's last start: {}</p>",
                esc(if o.last_start.is_empty() { "not recorded" } else { &o.last_start })
            );
        }
    }
    let list = |s: &mut String, v: &[String]| {
        if !v.is_empty() {
            *s += "<ul>";
            for n in v {
                let _ = write!(s, "<li>{}</li>", esc(n));
            }
            *s += "</ul>";
        }
    };
    if !found.is_empty() {
        s += "<h2>Outside the limits</h2>";
        list(&mut s, found);
    }
    list(&mut s, &o.notes);
    if o.voltage.last().is_some_and(|p| p.0 > 0.15) {
        let mut at = 0.0;
        let marks: Vec<(f64, String)> = o
            .steps
            .iter()
            .filter_map(|st| {
                let u = st.used.as_ref()?;
                let m = (at, st.name.clone());
                // (Between steps some seconds pass that no row belongs to.)
                at += f64::from(u.seconds + 10) / 3600.0;
                Some(m)
            })
            .collect();
        let c = Curve {
            name: "Battery".into(),
            x: "hours".into(),
            y: "mV".into(),
            log_x: false,
            points: o.voltage.clone(),
        };
        s += "<h2>Battery</h2>";
        s += &chart("Voltage", &[c], 50.0, if marks.len() > 1 { &marks } else { &[] });
    }
    if o.steps.iter().any(|s| s.used.is_some()) {
        s += &power(&o.steps);
    }
    for st in o.steps.iter().filter(|s| !s.figures.is_empty() || !s.notes.is_empty()) {
        s += &step(st, before);
    }
    let _ = write!(s, "<script>{SCRIPT}</script></html>");
    s
}

fn power(steps: &[Step]) -> String {
    let mut s = String::from(
        "<h2>Power and processor</h2><div class=\"wide\"><table><tr><th>Step</th><th>Time</th><th>mV/h</th>\
         <th>mA *</th><th>Runtime *</th><th>Idle</th><th>Decoding</th><th>Pages/s</th><th>Card/min</th>\
         <th>Underruns</th></tr>",
    );
    let opt = |v: Option<f64>, n: usize| v.map_or_else(|| "–".to_string(), |v| format!("{v:.n$}"));
    for st in steps {
        let Some(u) = &st.used else { continue };
        let _ = write!(
            s,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{:.0} %</td><td>{:.1} %</td>\
             <td>{:.1}</td><td>{:.0}</td><td>{}</td></tr>",
            esc(&st.name),
            if u.seconds < 120 { format!("{} s", u.seconds) } else { format!("{} min", u.seconds / 60) },
            opt(u.mv_per_h, 0),
            opt(u.milliamps, 1),
            u.hours.map_or_else(|| "–".into(), |h| format!("{h:.1} h")),
            u.idle,
            u.decode,
            u.loads_per_s,
            u.card_per_min,
            u.underruns
        );
    }
    s += "</table></div><p class=\"dim\">* Estimates from the battery gauge's typical curve and 370 mAh; only a \
          discharge run measures the runtime. – : less than ten minutes, too short.</p>";
    s += "<p>Time at each processor clock (MHz):</p><div class=\"wide\"><table><tr><th>Step</th>";
    for f in ["24", "48", "96", "144", "192", "288"] {
        let _ = write!(s, "<th>{f}</th>");
    }
    s += "</tr>";
    for st in steps {
        let Some(u) = &st.used else { continue };
        let _ = write!(s, "<tr><td>{}</td>", esc(&st.name));
        for l in u.levels {
            s +=
                &if l == 0.0 { "<td class=\"dim\">0</td>".to_string() } else { format!("<td>{l:.0} %</td>") };
        }
        s += "</tr>";
    }
    s + "</table></div>"
}

fn step(st: &Step, before: &BTreeMap<(String, String, String), f64>) -> String {
    let mut s = format!("<h2>{} <span class=\"dim\">volume {}</span></h2>", esc(&st.name), st.volume);
    let kinds: Vec<&str> = {
        let mut v: Vec<&str> = Vec::new();
        for c in &st.curves {
            let k = c.name.trim_end_matches([' ', 'L', 'R']);
            if !v.contains(&k) {
                v.push(k);
            }
        }
        v
    };
    for k in kinds {
        let c: Vec<Curve> = st.curves.iter().filter(|c| c.name.starts_with(k)).take(2).cloned().collect();
        let title = if k == "response" { "Frequency response against 1 kHz" } else { k };
        s += &chart(title, &c, if k == "response" { 6.0 } else { 10.0 }, &[]);
    }
    let known = st.figures.iter().any(|f| before.contains_key(&key(st, &f.name, &f.channel)));
    if !st.figures.is_empty() {
        s += "<table><tr><th>Figure</th><th>Left</th><th>Right</th><th></th>";
        s += if known { "<th>Last accepted</th></tr>" } else { "</tr>" };
        let mut done: Vec<&str> = Vec::new();
        for f in &st.figures {
            if done.contains(&f.name.as_str()) {
                continue;
            }
            done.push(&f.name);
            let of = |ch: &str| st.figures.iter().find(|g| g.name == f.name && g.channel == ch);
            let show = |g: Option<&super::analyse::Figure>| {
                g.map_or(String::new(), |g| {
                    let v = if g.value.abs() < 0.005 { 0.0 } else { g.value };
                    // The chain's own limit: at least this good.
                    let sign = match (g.limited, g.unit.starts_with("dB(")) {
                        (false, _) => "",
                        (true, true) => "≥ ",
                        (true, false) => "≤ ",
                    };
                    format!("{sign}{v:.2}")
                })
            };
            let _ = write!(s, "<tr><td>{}</td>", esc(&f.name));
            if f.channel.is_empty() {
                let _ = write!(s, "<td colspan=\"2\">{}</td>", show(Some(f)));
            } else {
                let _ = write!(s, "<td>{}</td><td>{}</td>", show(of("L")), show(of("R")));
            }
            let _ = write!(s, "<td>{}</td>", esc(&f.unit));
            if known {
                let was: Vec<String> = ["", "L", "R"]
                    .iter()
                    .filter_map(|ch| before.get(&key(st, &f.name, ch)).map(|v| format!("{v:.2}")))
                    .collect();
                let _ = write!(s, "<td>{}</td>", was.join(" / "));
            }
            s += "</tr>";
        }
        s += "</table>";
    }
    if !st.notes.is_empty() {
        s += "<ul>";
        for n in &st.notes {
            let _ = write!(s, "<li>{}</li>", esc(n));
        }
        s += "</ul>";
    }
    s
}

fn key(st: &Step, figure: &str, channel: &str) -> (String, String, String) {
    (word(&st.name), word(figure), channel.to_string())
}

/// `metrics/meas/history.csv`: this run's rows, once.
pub fn record(o: &Outcome, dir: &Path, accept: bool) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let (date, run) = (word(&o.date), o.run.to_string());
    crate::metrics::upsert(&dir.join("history.csv"), HISTORY, &history_rows(o, accept), |l| {
        let mut f = l.split(',');
        f.next() == Some(&date) && f.next() == Some(&run)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meas::analyse::Figure;
    use crate::meas::battery::tests::log;
    use crate::meas::battery::{Log, Use, usage};

    pub fn outcome() -> Outcome {
        let f = |name: &str, channel: &str, value: f64| Figure {
            name: name.into(),
            channel: channel.into(),
            value,
            unit: "dB".into(),
            limited: false,
        };
        let step = Step {
            name: "thd, loud".into(),
            volume: 20,
            figures: vec![f("THD+N", "L", -80.0), f("THD+N", "R", -70.0), f("balance", "", 0.1)],
            used: Some(Use { seconds: 3600, mv_per_h: Some(40.0), milliamps: Some(20.0), ..Use::default() }),
            ..Step::default()
        };
        Outcome {
            run: 3,
            title: "x, <y>".into(),
            date: "2026-01-02".into(),
            steps: vec![step],
            ..Outcome::default()
        }
    }

    #[test]
    fn limits_and_their_findings() {
        let o = outcome();
        let l = limits(
            "[audio]\n\"thd, loud/THD+N\" = { max = -75 }\n\"thd, loud/hum\" = { max = 1 }\n\"other/x\" = { min = 1.5 }\n\
             [battery]\n\"thd, loud/voltage falls\" = { min = 30, max = 50.5 }",
        )
        .unwrap();
        let v = findings(&o, &l);
        assert_eq!(v.len(), 2, "{v:?}");
        assert!(v[0].starts_with("thd, loud/THD+N R: -70.00 dB, allowed at most -75"));
        assert!(v[1].contains("no such figure"));
        for bad in [
            "[audio]\nx = 3",
            "[audio]\n\"a/b\" = { most = 3 }",
            "[audio]\n\"a/b\" = {}",
            "[battery]\nx = { max = 1 }",
        ] {
            assert!(limits(bad).is_err(), "{bad}");
        }
        // The file as it is: the tables are there, and right.
        let real = std::fs::read_to_string(crate::util::root().join("budgets.toml")).unwrap();
        assert!(real.contains("\n[audio]") && real.contains("\n[battery]"));
        limits(&real).unwrap();
    }

    #[test]
    fn history_keeps_the_last_accepted_run() {
        let dir = std::env::temp_dir().join(format!("orpheus-meas-history-{}", std::process::id()));
        let mut o = outcome();
        record(&o, &dir, true).unwrap();
        o.run = 4;
        o.steps[0].figures[0].value = -60.0;
        record(&o, &dir, false).unwrap();
        // Once more: its rows are replaced, not doubled.
        record(&o, &dir, false).unwrap();
        let t = std::fs::read_to_string(dir.join("history.csv")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(t.lines().count(), 1 + 2 * lines(&o).len());
        assert!(t.lines().all(|l| l.split(',').count() == 11));
        let a = accepted(&t, "x, <y>");
        assert_eq!(a[&("thd loud".into(), "THD+N".into(), "L".into())], -80.0);
        assert!(accepted(&t, "another plan").is_empty());
        let page = html(&o, &[], &a);
        assert!(page.contains("Last accepted") && page.contains("-80.00") && page.contains("x, &lt;y&gt;"));
    }

    /// A long run's page: the battery's line with the steps' names, a table
    /// for every picture, nothing drawn outside.
    #[test]
    fn a_long_run() {
        let l = Log::parse(&log(&[(900, 60.0, 2), (240, 90.0, 0), (900, 30.0, 0)])).unwrap();
        let mut o = outcome();
        let one = o.steps[0].clone();
        o.steps =
            ["music, screen off", "short", "standby"].map(|n| Step { name: n.into(), ..one.clone() }).into();
        for (i, s) in o.steps.iter_mut().enumerate() {
            s.used = usage(&l, i as u8);
        }
        let c = |ch: &str, d: f64| Curve {
            name: format!("THD+N {ch}"),
            x: "Hz".into(),
            y: "dB".into(),
            log_x: true,
            points: [(40.0, -70.0), (315.0, -82.0), (997.0, -84.0), (10_000.0, -76.0)]
                .map(|p| (p.0, p.1 + d))
                .into(),
        };
        o.steps[0].curves = vec![c("L", 0.0), c("R", 5.0)];
        o.voltage = l.rows.iter().map(|r| (f64::from(r.t_s) / 3600.0, f64::from(r.mv))).collect();
        let page = html(&o, &[], &BTreeMap::new());
        assert_eq!(page.matches("<svg").count(), page.matches("<summary>Table").count());
        assert!(page.contains(">standby</text>") && page.contains("Left") && !page.contains("NaN"));
        for p in page.split("points=\"").skip(1) {
            for xy in p.split('"').next().unwrap().split(' ') {
                let (x, y) = xy.split_once(',').unwrap();
                assert!(
                    (0.0..760.0).contains(&x.parse::<f64>().unwrap())
                        && (0.0..260.0).contains(&y.parse().unwrap())
                );
            }
        }
        if let Ok(p) = std::env::var("ORPHEUS_MEAS_PAGE") {
            std::fs::write(format!("{p}.long.html"), page).unwrap();
        }
    }

    #[test]
    fn axis_steps() {
        assert_eq!(ticks(0.0, 10.0, 5.0), [0.0, 2.0, 4.0, 6.0, 8.0, 10.0]);
        assert_eq!(ticks(3510.0, 3990.0, 5.0), [3600.0, 3700.0, 3800.0, 3900.0]);
        assert_eq!(
            (hertz(20_000.0), short(-0.5), short(4000.0)),
            ("20k".into(), "-0.5".into(), "4000".into())
        );
    }
}
