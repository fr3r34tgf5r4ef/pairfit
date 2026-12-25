use std::fs;
use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result};
use base64::prelude::{BASE64_STANDARD as STANDARD, Engine as _};
use serde::{Deserialize, Serialize};

use crate::agent::Setup;
use crate::bench::{Advice, Row, Run};
use crate::tasks::{Kind, Task};

#[derive(Serialize, Deserialize)]
pub struct Report {
    pub demo: bool,
    pub request: String,
    pub kind: Kind,
    pub spent_usd: f64,
    pub advice: Option<Advice>,
    pub rows: Vec<Row>,
    pub tasks: Vec<Task>,
    pub runs: Vec<Run>,
}

pub fn usd(value: f64) -> String {
    if value < 1.0 { format!("${value:.3}") } else { format!("${value:.2}") }
}

pub fn kind_label(kind: &Kind) -> String {
    let name = kind.name.replace('-', " ");
    format!("{}{}, {}", name[..1].to_uppercase(), &name[1..], kind.language.label())
}

/// One sentence a person can act on.
pub fn headline(advice: &Advice) -> String {
    match Setup::parse(&advice.setup) {
        Ok(s) => match &s.planner {
            Some(p) => format!(
                "Let {} plan and {} write the code",
                crate::agent::model_name(&p.model),
                crate::agent::model_name(&s.worker.model)
            ),
            None => format!("Let {} do the whole job", crate::agent::model_name(&s.worker.model)),
        },
        Err(_) => advice.setup.clone(),
    }
}

pub fn harnesses(id: &str) -> String {
    Setup::parse(id).map(|s| s.harnesses()).unwrap_or_default()
}

pub fn models(id: &str) -> String {
    Setup::parse(id).map_or_else(|_| id.to_owned(), |s| s.models())
}

pub fn details(a: &Advice) -> String {
    let mut text = format!(
        "In {}, it passed {} of {} runs at {} per task.",
        harnesses(&a.setup),
        a.passed,
        a.runs,
        usd(a.usd)
    );
    if a.setup == a.baseline {
        text += " No other setup passed as many runs for less.";
    }
    if let (Some(saving), Some(payback)) = (a.saving, a.payback) {
        text += &format!(
            " That is {} less than {} in {}, so this benchmark pays for itself after about {payback} similar tasks.",
            usd(saving),
            models(&a.baseline),
            harnesses(&a.baseline)
        );
    }
    text
}

pub const NO_ADVICE: &str = "No recommendation";
pub const NO_ADVICE_WHY: &str = "Too few setups finished all their runs, or nothing passed.";
pub const HINT: &str = "This is a hint from a few small tasks, not a general ranking.";

pub struct Style(bool);

impl Style {
    pub fn detect() -> Self {
        Style(std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none())
    }

    fn paint(&self, code: &str, text: &str) -> String {
        if self.0 { format!("\x1b[{code}m{text}\x1b[0m") } else { text.to_owned() }
    }

    pub fn bold(&self, t: &str) -> String {
        self.paint("1", t)
    }
    pub fn dim(&self, t: &str) -> String {
        self.paint("2", t)
    }
    pub fn good(&self, t: &str) -> String {
        self.paint("32", t)
    }
    pub fn bad(&self, t: &str) -> String {
        self.paint("31", t)
    }
    pub fn warn(&self, t: &str) -> String {
        self.paint("33", t)
    }
}

pub fn print_advice(advice: Option<&Advice>, s: &Style) {
    match advice {
        Some(a) => {
            println!("\n  {}", s.good(&s.bold(&headline(a))));
            println!("  {}", details(a).replace(". ", ".\n  "));
            println!("  {}", s.dim(HINT));
        }
        None => println!("\n  {}\n  {NO_ADVICE_WHY}", s.warn(NO_ADVICE)),
    }
}

pub fn print(report: &Report, s: &Style) {
    print_advice(report.advice.as_ref(), s);
    let best = report.advice.as_ref().map(|a| a.setup.as_str());
    let width = |get: fn(&str) -> String| {
        report.rows.iter().map(|r| get(&r.setup).chars().count()).max().unwrap_or(0)
    };
    let (w1, w2) = (width(models), width(harnesses));
    let top = report.rows.iter().filter_map(Row::cost).fold(0.0, f64::max);
    println!();
    for row in &report.rows {
        let dots: String = row.results.iter().map(|p| if *p { s.good("●") } else { s.bad("○") }).collect();
        let pad =
            " ".repeat(report.rows.iter().map(|r| r.results.len()).max().unwrap_or(0) - row.results.len());
        let cost = row.cost();
        let bar = |v: Option<f64>, ch: &str| {
            ch.repeat(if top > 0.0 { (v.unwrap_or(0.0) / top * 20.0).round() as usize } else { 0 })
        };
        let name = format!("{:<w1$}", models(&row.setup));
        println!(
            "  {} {}  {:<w2$}  {dots}{pad}  {:>7}  {}{}{}",
            if best == Some(row.setup.as_str()) { s.good("›") } else { " ".into() },
            if best == Some(row.setup.as_str()) { s.bold(&name) } else { name },
            harnesses(&row.setup),
            cost.map_or("-".into(), usd),
            bar(cost.and(row.plan_usd), "▓"),
            bar(cost.and(row.work_usd), "░"),
            if row.complete { "" } else { " incomplete" },
        );
    }
    println!("\n  {}", s.dim("● passed  ○ failed   Cost per task: ▓ plan  ░ work"));
}

pub fn map_table(lines: &[MapLine]) -> String {
    let mut text =
        "| Type of task | Requests | Use | In | Passed | Cost per task |\n|---|---|---|---|---|---|\n"
            .to_owned();
    for MapLine { label, requests: count, advice } in lines {
        text += &match advice {
            Some(a) => format!(
                "| {label} | {count} | {} | {} | {}/{} | {} |\n",
                models(&a.setup),
                harnesses(&a.setup),
                a.passed,
                a.runs,
                usd(a.usd)
            ),
            None => format!("| {label} | {count} | no answer yet | - | - | - |\n"),
        };
    }
    text
}

fn esc(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn style() -> String {
    include_str!("report.css")
        .replace("{{sans}}", &STANDARD.encode(include_bytes!("../assets/sans.woff2")))
        .replace("{{display}}", &STANDARD.encode(include_bytes!("../assets/display.woff2")))
}

/// Two parts that join like a dovetail, or one solid part. Lengths are percent of the row.
fn block(plan: f64, work: f64) -> String {
    let plan =
        if plan > 0.0 { format!("<b class=plan style=\"width:{plan:.1}%\"></b>") } else { String::new() };
    format!("{plan}<b class=work style=\"width:{work:.1}%\"></b>")
}

fn percent(value: Option<f64>, of: f64) -> f64 {
    if of > 0.0 { value.unwrap_or(0.0) / of * 100.0 } else { 0.0 }
}

/// The advised setup, as long as its cost. The dashed part is what it saves against the baseline.
fn hero(report: &Report) -> String {
    let Some(advice) = &report.advice else { return String::new() };
    let Some(row) = report.rows.iter().find(|r| r.setup == advice.setup) else { return String::new() };
    let Ok(setup) = Setup::parse(&advice.setup) else { return String::new() };
    if advice.usd <= 0.0 {
        return String::new();
    }
    let full = advice.usd + advice.saving.unwrap_or(0.0);
    let (plan, work) = (percent(row.plan_usd, full), percent(row.work_usd, full));
    let part = |width: f64, label: String, value: f64| {
        format!("<p style=\"--w:{width:.1}\"><span>{}<strong>{}</strong></span></p>", esc(&label), usd(value))
    };
    let mut parts = String::new();
    if let Some(p) = &setup.planner {
        parts +=
            &part(plan, format!("{} plans", crate::agent::model_name(&p.model)), row.plan_usd.unwrap_or(0.0));
    }
    parts += &part(
        work,
        format!("{} does the work", crate::agent::model_name(&setup.worker.model)),
        row.work_usd.unwrap_or(0.0),
    );
    let mut left = "";
    if let Some(saving) = advice.saving {
        left = "<b class=left></b>";
        parts +=
            &part(percent(Some(saving), full), format!("Saved against {}", models(&advice.baseline)), saving);
    }
    format!(
        "<div class=\"block hero\" aria-hidden=true>{}{left}</div><div class=parts>{parts}</div>",
        block(plan, work)
    )
}

/// Total spending with the baseline and with the advice, including the price of the benchmark.
fn payback(report: &Report) -> String {
    let Some(a) = &report.advice else { return String::new() };
    let (Some(saving), Some(tasks)) = (a.saving, a.payback) else { return String::new() };
    let cross = report.spent_usd / saving;
    let end = (tasks * 2).max(2);
    let (one, two) = ((a.usd + saving) * end as f64, report.spent_usd + a.usd * end as f64);
    let y = |v: f64| 100.0 - v / one * 100.0;
    let (cx, cy) = (cross / end as f64 * 100.0, y((a.usd + saving) * cross));
    format!(
        "<section class=payback><h2>It pays off after about {tasks} tasks</h2>\
         <p>Total spending as you do more tasks like these. The second line starts higher because it includes the benchmark.</p>\
         <figure role=img aria-label=\"After {end} tasks: {one_usd} with {base}, {two_usd} with {best} and the benchmark\">\
         <svg viewBox=\"0 0 100 100\" preserveAspectRatio=none aria-hidden=true>\
         <path class=gain d=\"M{cx:.2} {cy:.2}L100 0V{y2:.2}Z\"/><path class=one d=\"M0 100L100 0\"/>\
         <path class=two d=\"M0 {y0:.2}L100 {y2:.2}\"/></svg>\
         <span class=point style=\"left:{cx:.2}%;top:{cy:.2}%\"></span>\
         <p class=note style=\"right:0;bottom:calc(100% + 10px);text-align:right\"><strong>{base}</strong>{one_usd}</p>\
         <p class=note style=\"right:0;top:calc({y2:.2}% + var(--drop));text-align:right\"><strong>{best}</strong>{two_usd}</p>\
         </figure><p class=axis><span>0 tasks</span><span>{tasks}</span><span>{end} tasks</span></p></section>",
        one_usd = usd(one),
        two_usd = usd(two),
        base = esc(&models(&a.baseline)),
        best = esc(&models(&a.setup)),
        y0 = y(report.spent_usd),
        y2 = y(two),
    )
}

pub fn html(report: &Report) -> String {
    let top = report.rows.iter().filter_map(Row::cost).fold(0.0, f64::max);
    let best = report.advice.as_ref().map(|a| a.setup.as_str());
    let mut rows = String::new();
    for row in &report.rows {
        let dots: String =
            row.results.iter().map(|p| if *p { "<i class=pass></i>" } else { "<i></i>" }).collect();
        let bar = row
            .cost()
            .map_or(String::new(), |_| block(percent(row.plan_usd, top), percent(row.work_usd, top)));
        rows += &format!(
            "<li{}><div class=who>{}<strong>{}</strong><span>{}{}</span>\
             <div class=dots role=img aria-label=\"{} of {} runs passed\">{dots}</div></div>\
             <div class=block aria-hidden=true>{bar}</div>\
             <div class=cost><strong>{}</strong><span>{:.0} s</span></div></li>",
            if best == Some(row.setup.as_str()) { " class=best" } else { "" },
            if best == Some(row.setup.as_str()) { "<em>Best choice</em>" } else { "" },
            esc(&models(&row.setup)),
            esc(&harnesses(&row.setup)),
            if row.complete { "" } else { ", incomplete" },
            row.passed(),
            row.results.len(),
            row.cost().map_or("no data".into(), usd),
            row.seconds,
        );
    }
    let (title, why) = match &report.advice {
        Some(a) => (headline(a), details(a)),
        None => (NO_ADVICE.to_owned(), NO_ADVICE_WHY.to_owned()),
    };
    let tasks: String = report
        .tasks
        .iter()
        .map(|t| format!("<details><summary>{}</summary><p>{}</p></details>", esc(&t.name), esc(&t.prompt)))
        .collect();
    let demo = if report.demo {
        "<p class=demo>Demo with simulated numbers. It says nothing about real models.</p>"
    } else {
        ""
    };
    include_str!("report.html")
        .replace("{{style}}", &style())
        .replace("{{demo}}", demo)
        .replace("{{kind}}", &esc(&kind_label(&report.kind)))
        .replace("{{spent}}", &usd(report.spent_usd))
        .replace("{{hero}}", &hero(report))
        .replace("{{payback}}", &payback(report))
        .replace("{{rows}}", &rows)
        .replace("{{hint}}", HINT)
        .replace("{{title}}", &esc(&title))
        .replace("{{why}}", &esc(&why))
        // User and model text goes last, so markers inside it stay as text.
        .replace("{{tasks}}", &tasks.replace("{{", "{&#123;"))
        .replace("{{request}}", &esc(&report.request))
}

/// One line of the map: a type of task and what to use for it.
pub struct MapLine {
    pub label: String,
    pub requests: usize,
    pub advice: Option<Advice>,
}

pub fn map_html(lines: &[MapLine], spent: f64) -> String {
    let top = lines.iter().filter_map(|l| l.advice.as_ref()).map(|a| a.usd).fold(0.0, f64::max);
    let plural = |n: usize| format!("{n} request{}", if n == 1 { "" } else { "s" });
    let rows: String = lines
        .iter()
        .map(|l| {
            let (setup, bar, cost) = match &l.advice {
                Some(a) => (
                    format!(
                        "<strong>{}</strong><span>{}, {}/{} passed</span>",
                        esc(&models(&a.setup)),
                        esc(&harnesses(&a.setup)),
                        a.passed,
                        a.runs
                    ),
                    block(percent(Some(a.plan_usd), top), percent(Some(a.usd - a.plan_usd), top)),
                    usd(a.usd),
                ),
                None => ("<strong>No answer yet</strong>".to_owned(), String::new(), String::new()),
            };
            format!(
                "<li><div class=who><em>{}</em>{setup}</div><div class=block aria-hidden=true>{bar}</div>\
                 <div class=cost><strong>{cost}</strong><span>{}</span></div></li>",
                esc(&l.label),
                plural(l.requests),
            )
        })
        .collect();
    include_str!("map.html")
        .replace("{{style}}", &style())
        .replace("{{count}}", &plural(lines.iter().map(|l| l.requests).sum()))
        .replace("{{hint}}", HINT)
        .replace("{{spent}}", &usd(spent))
        .replace("{{rows}}", &rows)
}

pub fn save(report: &Report, out: &Path) -> Result<()> {
    fs::create_dir_all(out).with_context(|| format!("could not create {}", out.display()))?;
    fs::write(out.join("results.json"), serde_json::to_string_pretty(report)?)?;
    fs::write(out.join("report.html"), html(report))?;
    Ok(())
}
