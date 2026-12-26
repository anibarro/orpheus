//! A run's log (`orpheus_meas::log`): parsed, and what it says about each
//! step's use of the battery and the processor.

use anyhow::{Result, ensure};
use orpheus_meas::log::COLUMNS;
use serde::{Deserialize, Serialize};

/// The cell (01-hardware): to turn percent into milliamperes.
const CELL_MAH: f64 = 370.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub t_s: u32,
    pub step: u8,
    pub mv: u32,
    pub secs: [u32; 6],
    pub idle: u32,
    pub play_s: u32,
    pub dec_us: u32,
    pub loads: u32,
    pub card_io: u32,
    pub underruns: u32,
    pub corrupt: u32,
    pub head: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub ms: u32,
    pub step: u8,
    pub what: String,
}

#[derive(Clone, Debug, Default)]
pub struct Log {
    pub run: u16,
    pub plan: u32,
    pub rows: Vec<Row>,
    pub events: Vec<Event>,
    /// How the run ended; `None`: it was cut off.
    pub end: Option<String>,
    pub lost: u32,
    /// Lines that are none (a write cut off, and made again).
    pub torn: u32,
}

impl Log {
    pub fn parse(text: &str) -> Result<Log> {
        ensure!(text.starts_with("# orpheus meas log v1 "), "not a measurement log");
        ensure!(text.lines().nth(1).is_none_or(|l| l == COLUMNS), "its columns are not this tool's");
        let mut o = Log::default();
        let field = |l: &str, k: &str| -> Option<u32> {
            l.split_whitespace().find_map(|w| w.strip_prefix(k)?.strip_prefix('='))?.parse().ok()
        };
        for l in text.lines() {
            if l.starts_with("# orpheus meas log v1 ") {
                if let (Some(r), Some(p)) = (field(l, "run"), field(l, "plan")) {
                    (o.run, o.plan) = (r as u16, p);
                }
            } else if let Some(n) = l.strip_prefix("# lost ").and_then(|n| n.parse::<u32>().ok()) {
                o.lost += n;
            } else if let Some(e) = l.strip_prefix("# t=").and_then(event) {
                // A write that failed after all of it was there comes twice.
                if !o.events.contains(&e) {
                    if let Some(x) = e.what.strip_prefix("end ") {
                        o.end = Some(x.to_string());
                    }
                    o.events.push(e);
                }
            } else if let Some(r) = row(l) {
                if o.rows.last().is_none_or(|p| p.t_s < r.t_s) {
                    o.rows.push(r);
                }
            } else if !l.is_empty() && l != COLUMNS {
                o.torn += 1;
            }
        }
        Ok(o)
    }

    /// When `what` happened first in step `i`, ms.
    #[must_use]
    pub fn time(&self, i: u8, what: &str) -> Option<u32> {
        self.events.iter().find(|e| e.step == i && e.what == what).map(|e| e.ms)
    }

    fn of(&self, i: u8) -> Vec<&Row> {
        // Only the step itself: rows end with its marker's end.
        let begin = self.time(i, "begin").unwrap_or(u32::MAX) / 1000;
        self.rows.iter().filter(|r| r.step == i && r.t_s > begin).collect()
    }
}

fn event(l: &str) -> Option<Event> {
    let mut w = l.splitn(3, ' ');
    let ms = w.next()?.parse().ok()?;
    let step = w.next()?.strip_prefix("step=")?.parse().ok()?;
    let (what, mv) = w.next()?.split_once(" mv=")?;
    mv.split(' ').next()?.parse::<u32>().ok()?;
    Some(Event { ms, step, what: what.to_string() })
}

fn row(l: &str) -> Option<Row> {
    let f: Vec<&str> = l.split(',').collect();
    if f.len() != COLUMNS.split(',').count() {
        return None;
    }
    let v: Vec<u32> = f[..f.len() - 1].iter().map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let mut secs = [0; 6];
    secs.copy_from_slice(&v[5..11]);
    Some(Row {
        t_s: v[0],
        step: u8::try_from(v[1]).ok()?,
        mv: v[2],
        secs,
        idle: v[11],
        play_s: v[12],
        dec_us: v[13],
        loads: v[15],
        card_io: v[16],
        underruns: v[17],
        corrupt: v[18],
        head: v[19],
    })
}

/// A step's figures from its rows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Use {
    pub seconds: u32,
    pub mv_first: u32,
    pub mv_last: u32,
    /// Falling, mV an hour, least squares.
    pub mv_per_h: Option<f64>,
    /// Of the battery an hour by the gauge's curve; hours for a whole one;
    /// the current that is of the cell's 370 mAh. Estimates: the curve is a
    /// typical one until the discharge runs give the cell's own.
    pub percent_per_h: Option<f64>,
    pub hours: Option<f64>,
    pub milliamps: Option<f64>,
    /// Share of the time at each clock level, %.
    pub levels: [f64; 6],
    pub idle: f64,
    pub playing: f64,
    /// Decoding, % of the time.
    pub decode: f64,
    pub loads_per_s: f64,
    pub card_per_min: f64,
    pub underruns: u32,
    pub corrupt: u32,
    /// Least frames at the DAC while something played.
    pub headroom: Option<u32>,
}

/// The gauge's percentage without its rounding.
fn percent(mv: f64) -> f64 {
    let (a, b) = ((mv - 25.0) as u32, (mv + 25.0) as u32);
    (a..b).map(|m| f64::from(orpheus_power::gauge::percent(m))).sum::<f64>() / f64::from(b - a)
}

#[must_use]
pub fn usage(l: &Log, i: u8) -> Option<Use> {
    let rows = l.of(i);
    let (first, last) = (rows.first()?, rows.last()?);
    let seconds: u32 = rows.iter().flat_map(|r| r.secs).sum();
    let s = f64::from(seconds.max(1));
    let sum = |f: fn(&Row) -> u32| rows.iter().map(|r| f64::from(f(r))).sum::<f64>();
    // The cell needs some minutes to settle to a new load.
    let settled = first.t_s + (seconds / 5).min(600);
    let pts: Vec<(f64, f64)> = rows
        .iter()
        .filter(|r| r.t_s >= settled)
        .map(|r| (f64::from(r.t_s) / 3600.0, f64::from(r.mv)))
        .collect();
    // Under ten minutes the ADC's steps are most of it.
    let line = if seconds >= 600 { crate::drain::fit(&pts) } else { None };
    let percent_per_h = line.map(|(slope, zero, _)| {
        let (a, b) = (pts[0].0, pts[pts.len() - 1].0);
        (percent(zero + slope * a) - percent(zero + slope * b)) / (b - a)
    });
    let mut levels = [0.0; 6];
    for r in &rows {
        for (l, s2) in levels.iter_mut().zip(r.secs) {
            *l += f64::from(s2) / s * 100.0;
        }
    }
    let used = percent_per_h.filter(|p| *p > 0.05);
    Some(Use {
        seconds,
        mv_first: first.mv,
        mv_last: last.mv,
        mv_per_h: line.map(|(s, _, _)| -s),
        percent_per_h,
        hours: used.map(|p| 100.0 / p),
        milliamps: used.map(|p| CELL_MAH * p / 100.0),
        levels,
        idle: sum(|r| r.idle * r.secs.iter().sum::<u32>()) / s,
        playing: sum(|r| r.play_s) / s * 100.0,
        decode: sum(|r| r.dec_us) / s / 1e4,
        loads_per_s: sum(|r| r.loads) / s,
        card_per_min: sum(|r| r.card_io) / s * 60.0,
        underruns: sum(|r| r.underruns) as u32,
        corrupt: sum(|r| r.corrupt) as u32,
        headroom: rows.iter().filter(|r| r.play_s > 0).map(|r| r.head).min().filter(|h| *h < 0xFFFF),
    })
}

/// Clicks against the log: how much the clicks in each row go with a
/// column of it (correlation, −1 to 1), the strongest first.
#[must_use]
pub fn goes_with(l: &Log, i: u8, clicks_ms: &[u32]) -> Vec<(&'static str, f64)> {
    // Whole rows only: a short one has less of everything.
    let mut rows = l.of(i);
    rows.retain(|r| r.secs.iter().sum::<u32>() >= 9);
    if rows.len() < 12 || clicks_ms.is_empty() {
        return Vec::new();
    }
    let y: Vec<f64> = rows
        .iter()
        .map(|r| {
            let from = r.t_s.saturating_sub(r.secs.iter().sum());
            clicks_ms.iter().filter(|c| (from * 1000..r.t_s * 1000).contains(*c)).count() as f64
        })
        .collect();
    type Col = (&'static str, fn(&Row) -> u32);
    let cols: [Col; 4] = [
        ("card access", |r| r.card_io),
        ("code page loads", |r| r.loads),
        ("decoding time", |r| r.dec_us),
        ("processor busy", |r| 100 - r.idle.min(100)),
    ];
    let mut v: Vec<(&str, f64)> = cols
        .iter()
        .filter_map(|(n, f)| {
            let x: Vec<f64> = rows.iter().map(|r| f64::from(f(r))).collect();
            let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
            let (mx, my) = (mean(&x), mean(&y));
            let cov: f64 = x.iter().zip(&y).map(|(a, b)| (a - mx) * (b - my)).sum();
            let var = |v: &[f64], m: f64| v.iter().map(|a| (a - m).powi(2)).sum::<f64>();
            let d = (var(&x, mx) * var(&y, my)).sqrt();
            (d > 0.0).then(|| (*n, cov / d))
        })
        .collect();
    v.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
    v
}

#[cfg(test)]
pub(super) mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// A log of steps of `rows` rows each, every one falling at its rate.
    pub fn log(steps: &[(u32, f64, usize)]) -> String {
        let mut s =
            format!("# orpheus meas log v1 run=3 plan=77 steps={} floor=3550\n{COLUMNS}\n", steps.len());
        let (mut t, mut mv) = (100u32, 4000.0);
        for (i, (rows, per_h, level)) in steps.iter().enumerate() {
            let _ = writeln!(
                s,
                "# t={}000 step={i} mark mv={mv:.0}\n# t={}000 step={i} begin mv={mv:.0}",
                t - 3,
                t
            );
            for r in 0..*rows {
                t += 10;
                mv -= per_h / 360.0;
                let mut lv = [0; 6];
                lv[*level] = 10;
                let lv = lv.map(|v| v.to_string()).join(",");
                let _ = writeln!(
                    s,
                    "{t},{i},{mv:.0},{mv:.0},50,{lv},70,10,1500000,300,250,{},0,0,2000,0,0,off",
                    40 + r % 7
                );
            }
            let _ = writeln!(s, "# t={t}000 step={i} over mv={mv:.0}");
            t += 20;
        }
        let _ = writeln!(s, "# t={t}000 step={} end done mv={mv:.0}", steps.len());
        s
    }

    #[test]
    fn each_step_by_itself() {
        let l = Log::parse(&log(&[(360, 40.0, 0), (360, 120.0, 3)])).unwrap();
        assert_eq!((l.run, l.plan, l.end.as_deref(), l.torn), (3, 77, Some("done"), 0));
        let (a, b) = (usage(&l, 0).unwrap(), usage(&l, 1).unwrap());
        assert_eq!((a.seconds, b.seconds), (3600, 3600));
        assert!((a.mv_per_h.unwrap() - 40.0).abs() < 1.0 && (b.mv_per_h.unwrap() - 120.0).abs() < 1.0);
        assert!(a.levels[0] > 99.99 && b.levels[3] > 99.99 && b.levels[0] == 0.0);
        assert!((a.decode - 15.0).abs() < 1e-9 && (a.loads_per_s - 25.0).abs() < 1e-9 && a.idle == 70.0);
        // The gauge's curve between these voltages, over the settled part.
        let want =
            f64::from(orpheus_power::gauge::percent(3952)) - f64::from(orpheus_power::gauge::percent(3848));
        let got = b.percent_per_h.unwrap() * 50.0 / 60.0;
        assert!((got - want).abs() < 2.5, "{got} {want}");
        assert!((b.hours.unwrap() * b.milliamps.unwrap() - 370.0).abs() < 1e-6);
        assert_eq!(a.headroom, Some(2000));
        // Too short for a slope.
        assert!(usage(&Log::parse(&log(&[(20, 40.0, 0)])).unwrap(), 0).unwrap().mv_per_h.is_none());
    }

    /// Whatever a cut or a repeated write leaves behind.
    #[test]
    fn damaged_logs() {
        let t = log(&[(30, 60.0, 1), (30, 60.0, 2)]);
        let whole = Log::parse(&t).unwrap();
        for cut in 0..t.len() {
            if let Ok(l) = Log::parse(&t[..cut]) {
                assert!(l.rows.len() <= 60 && l.torn <= 1);
                assert!(l.end.is_none() || cut + 10 > t.len(), "{cut}");
                let _ = (usage(&l, 0), usage(&l, 1));
            }
        }
        // The last 900 bytes once more, after a line end.
        let from = t.len() - 900;
        let twice = format!("{}\n{}", &t[..t.len() - 40], &t[from + t[from..].find('\n').unwrap() + 1..]);
        let l = Log::parse(&twice).unwrap();
        assert_eq!((l.rows, l.events), (whole.rows, whole.events));
    }

    #[test]
    fn clicks_with_the_card() {
        let l = Log::parse(&log(&[(60, 10.0, 0)])).unwrap();
        // As many clicks in each row as its card accesses over 40.
        let clicks: Vec<u32> =
            l.rows.iter().flat_map(|r| (0..r.card_io - 40).map(|k| (r.t_s - 9) * 1000 + k * 100)).collect();
        let v = goes_with(&l, 0, &clicks);
        assert_eq!(v[0].0, "card access");
        assert!(v[0].1 > 0.99, "{v:?}");
    }
}
