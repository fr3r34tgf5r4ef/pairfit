//! Finds the cheapest harness and model pair that can do your kind of coding task.
mod agent;
mod bench;
mod process;
mod report;
mod tasks;

use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};

use agent::{Agents, Harness, Setup, Step};
use bench::{Advice, Limits, Row, Status};
use report::{Report, Style};
use tasks::{Author, Kind, Language};

const DEVIN_SETUPS: [&str; 3] = ["devin:opus", "devin:swe", "devin:opus>devin:swe"];
const CLAUDE_SETUPS: [&str; 5] = [
    "claude:opus",
    "claude:sonnet",
    "claude:opus>claude:sonnet",
    "pi:anthropic/claude-sonnet-5-6",
    "pi:anthropic/claude-opus-5-6>pi:anthropic/claude-sonnet-5-6",
];
const DAY: u64 = 86_400;
const CACHE_DAYS: u64 = 30;

#[derive(Parser)]
#[command(version, about = "Find the cheapest harness and model pair that can do your kind of coding task")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Benchmark setups on small tasks like yours
    Advise {
        /// What you want to do, in your own words
        request: String,
        #[command(flatten)]
        options: Box<Options>,
    },
    /// Benchmark each type of task in a list of your past requests
    Map {
        /// Text file with one request per line
        file: PathBuf,
        #[command(flatten)]
        options: Box<Options>,
    },
    /// Show a sample report with simulated numbers
    Demo {
        #[arg(long, default_value = "pairfit-demo")]
        out: PathBuf,
    },
    /// Check that the needed tools are installed
    Doctor,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum With {
    Devin,
    Claude,
}

#[derive(Args)]
struct Options {
    /// Your project, so the test tasks match it
    #[arg(long)]
    repo: Option<PathBuf>,
    /// Default setups to compare. Without this: Devin if it is installed, else Claude Code and Pi
    #[arg(long)]
    with: Option<With>,
    /// Setup to compare, can be repeated; the first is the baseline
    #[arg(long = "setup", value_name = "PLANNER>WORKER")]
    setups: Vec<String>,
    /// Test tasks to make
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u8).range(1..=20))]
    tasks: u8,
    /// Runs per task and setup
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=50))]
    runs: u8,
    /// Runs at the same time
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=16))]
    jobs: u8,
    /// Start no new runs after spending this much
    #[arg(long, default_value_t = 10.0)]
    max_usd: f64,
    /// Limit for one Claude Code step
    #[arg(long, default_value_t = 1.0)]
    max_step_usd: f64,
    /// Seconds for one agent step
    #[arg(long, default_value_t = 600)]
    timeout: u64,
    /// Seconds for one hidden check
    #[arg(long, default_value_t = 60)]
    check_timeout: u64,
    /// Agent that writes the test tasks, such as devin:opus or claude:opus
    #[arg(long, value_name = "HARNESS:MODEL")]
    writer: Option<String>,
    /// Agent that finds the task type, such as devin:swe or claude:haiku
    #[arg(long, value_name = "HARNESS:MODEL")]
    sorter: Option<String>,
    /// Dollars per million tokens for a Devin model that reports no cost; use MODEL=0 if it is free
    #[arg(long = "price", value_name = "MODEL=INPUT/CACHE_READ/CACHE_WRITE/OUTPUT")]
    prices: Vec<String>,
    /// Ignore the saved result
    #[arg(long)]
    fresh: bool,
    /// Do not ask before starting
    #[arg(long, short)]
    yes: bool,
    #[arg(long, default_value = "pairfit-results")]
    out: PathBuf,
    /// Path to Devin CLI
    #[arg(long, default_value = "devin")]
    devin: String,
    /// Path to Claude Code
    #[arg(long, default_value = "claude")]
    claude: String,
    /// Path to Pi
    #[arg(long, default_value = "pi")]
    pi: String,
    /// File with saved results
    #[arg(long)]
    cache: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    time: u64,
    advice: Advice,
}

type Cache = BTreeMap<String, Saved>;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn cache_path(args: &Options) -> Result<PathBuf> {
    if let Some(path) = &args.cache {
        return Ok(path.clone());
    }
    let home = std::env::home_dir().context("no home folder; use --cache")?;
    Ok(home.join(".cache/pairfit/results.json"))
}

fn load_cache(path: &Path) -> Cache {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn author_step(text: &str) -> Result<Step> {
    let setup = Setup::parse(text)?;
    if setup.planner.is_some() || setup.uses(Harness::Pi) {
        bail!("'{text}' cannot write or sort tasks; use one Devin or Claude Code model");
    }
    Ok(setup.worker)
}

fn choose_setups(args: &Options, with: With, s: &Style) -> Result<Vec<Setup>> {
    let custom = !args.setups.is_empty();
    let texts: Vec<&str> = match (custom, with) {
        (true, _) => args.setups.iter().map(String::as_str).collect(),
        (false, With::Devin) => DEVIN_SETUPS.to_vec(),
        (false, With::Claude) => CLAUDE_SETUPS.to_vec(),
    };
    let mut setups: Vec<Setup> = Vec::new();
    for text in texts {
        let setup = Setup::parse(text)?;
        if !setups.contains(&setup) {
            setups.push(setup);
        }
    }
    if setups.iter().any(|x| x.uses(Harness::Pi)) && which::which(&args.pi).is_err() {
        if custom {
            bail!("Pi not found; install it or choose other setups");
        }
        println!("  {} Pi not found, so only Claude Code is compared.", s.warn("!"));
        setups.retain(|x| !x.uses(Harness::Pi));
    }
    if setups.len() < 2 {
        bail!("give at least two different setups");
    }
    Ok(setups)
}

fn confirm(args: &Options, runs: usize, each: &str) -> Result<bool> {
    println!("  Up to {runs} runs{each}. New runs stop after about {}.", report::usd(args.max_usd));
    println!("  Agents and generated code run with your permissions. Use a container or VM.");
    if args.yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        bail!("add --yes to start without a question");
    }
    print!("  Start? [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().eq_ignore_ascii_case("y"))
}

/// Everything that stays the same between benchmarks.
struct Session<'a> {
    args: &'a Options,
    s: &'a Style,
    setups: Vec<Setup>,
    repo: Option<PathBuf>,
    agents: Agents,
    sorter: Step,
    writer: Step,
}

struct Answer {
    advice: Option<Advice>,
    spent: f64,
}

fn prepare<'a>(args: &'a Options, s: &'a Style) -> Result<Session<'a>> {
    if !(args.max_usd > 0.0 && args.max_step_usd > 0.0) {
        bail!("money limits must be above 0");
    }
    let with =
        args.with.unwrap_or(if which::which(&args.devin).is_ok() { With::Devin } else { With::Claude });
    let (writer, sorter) = match with {
        With::Devin => ("devin:opus", "devin:swe"),
        With::Claude => ("claude:opus", "claude:haiku"),
    };
    let writer = author_step(args.writer.as_deref().unwrap_or(writer))?;
    let sorter = author_step(args.sorter.as_deref().unwrap_or(sorter))?;
    let prices = args.prices.iter().map(|p| agent::parse_price(p)).collect::<Result<_>>()?;
    let setups = choose_setups(args, with, s)?;
    for (harness, path) in [(Harness::Devin, &args.devin), (Harness::Claude, &args.claude)] {
        let used =
            setups.iter().any(|x| x.uses(harness)) || [&writer, &sorter].iter().any(|x| x.harness == harness);
        if used && which::which(path).is_err() {
            bail!("{} not found; install it and sign in, then run 'pairfit doctor'", harness.label());
        }
    }
    let repo = match &args.repo {
        Some(p) => Some(
            p.canonicalize()
                .ok()
                .filter(|p| p.is_dir())
                .with_context(|| format!("{} is not a folder", p.display()))?,
        ),
        None => None,
    };
    let agents = Agents {
        devin: args.devin.clone(),
        prices,
        claude: args.claude.clone(),
        pi: args.pi.clone(),
        timeout: Duration::from_secs(args.timeout),
        max_step_usd: args.max_step_usd,
    };
    Ok(Session { args, s, setups, repo, agents, sorter, writer })
}

impl Session<'_> {
    fn author(&self) -> Author<'_> {
        Author {
            agents: &self.agents,
            sorter: &self.sorter,
            writer: &self.writer,
            check_limit: Duration::from_secs(self.args.check_timeout),
        }
    }

    fn runs_per_type(&self) -> usize {
        self.args.tasks as usize * self.args.runs as usize * self.setups.len()
    }

    /// Get advice for one type of task. `sorting` is what finding the type cost.
    fn benchmark(&self, request: &str, kind: Kind, sorting: f64, max_usd: f64, out: &Path) -> Result<Answer> {
        let Session { args, s, setups, repo, agents, .. } = self;
        let author = self.author();
        let check = author.check_limit;
        let mut ids: Vec<&str> = setups.iter().map(|x| x.id.as_str()).collect();
        ids.sort_unstable();
        let key = format!("{} | {} | {}", kind.name, kind.language.label(), ids.join(" | "));
        let path = cache_path(args)?;
        let mut cache = load_cache(&path);
        if let Some(saved) = cache.get(&key).filter(|_| !args.fresh) {
            let days = now().saturating_sub(saved.time) / DAY;
            if days < CACHE_DAYS {
                println!("  Saved result, {days} days old. Use --fresh to test again.");
                report::print_advice(Some(&saved.advice), s);
                return Ok(Answer { advice: Some(saved.advice.clone()), spent: sorting });
            }
        }

        println!("  {}", s.dim("Writing and testing the tasks"));
        let (tasks, writing) =
            author.write_tasks(request, &kind, args.tasks as usize, repo.as_deref(), |name, result| {
                match result {
                    Ok(()) => println!("  {} {name}", s.good("✓")),
                    Err(e) => println!("  {} {name}: {e}", s.bad("✗")),
                }
            })?;
        println!();
        let limits = Limits { rounds: args.runs as usize, jobs: args.jobs as usize, max_usd, check };
        let (runs, spent) = bench::run_all(
            setups,
            &tasks,
            kind.language,
            agents,
            &limits,
            sorting + writing,
            |done, total, setup, run| {
                let mark = match run.status {
                    Status::Pass => s.good("✓"),
                    Status::Fail => s.bad("○"),
                    Status::Error => s.warn("!"),
                };
                let note = if run.note.is_empty() {
                    String::new()
                } else {
                    format!("  {}", run.note.replace('\n', " "))
                };
                println!(
                    "  {} {mark} {}  {}",
                    s.dim(&format!("{done:>2}/{total}")),
                    setup.models(),
                    s.dim(&format!("{}, {}{note}", setup.harnesses(), run.task)),
                );
            },
        )?;
        if process::stopped() {
            println!("  Stopped by you. Saving what is done.");
        } else if spent >= max_usd {
            println!("  Money limit reached.");
        }
        if runs.iter().any(|r| r.status != Status::Error && (r.plan_usd.is_none() || r.work_usd.is_none())) {
            println!(
                "  {} Some runs reported no cost, so they cannot be compared. Use --price.",
                s.warn("!")
            );
        }

        let rows = bench::summarize(setups, &tasks, args.runs as usize, &runs);
        let report = Report {
            demo: false,
            request: request.to_owned(),
            advice: bench::recommend(&rows, spent),
            spent_usd: spent,
            kind,
            rows,
            tasks,
            runs,
        };
        report::save(&report, out)?;
        report::print(&report, s);
        println!("  Spent {}. Report: {}\n", report::usd(spent), out.join("report.html").display());
        if let (Some(advice), true) = (&report.advice, report.rows.iter().all(|r| r.complete)) {
            cache.insert(key, Saved { time: now(), advice: advice.clone() });
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, serde_json::to_string_pretty(&cache)?)?;
        }
        Ok(Answer { advice: report.advice, spent })
    }
}

fn advise(request: &str, args: &Options, s: &Style) -> Result<bool> {
    println!("\n  {}  {}\n", s.bold("pairfit"), s.dim(request));
    let session = prepare(args, s)?;
    if !confirm(args, session.runs_per_type(), "")? {
        return Ok(false);
    }
    let (kind, sorting) = session.author().classify(request)?;
    println!("\n  {}  {}", s.dim("Type"), report::kind_label(&kind));
    let answer = session.benchmark(request, kind, sorting, args.max_usd, &args.out)?;
    Ok(answer.advice.is_some())
}

/// Sort past requests by type, benchmark each type, and print one table.
fn map(file: &Path, args: &Options, s: &Style) -> Result<bool> {
    let text = std::fs::read_to_string(file).with_context(|| format!("could not read {}", file.display()))?;
    let requests: Vec<&str> =
        text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
    if requests.is_empty() {
        bail!("{} has no requests; write one per line", file.display());
    }
    println!("\n  {}  {}\n", s.bold("pairfit"), s.dim(&format!("{} requests", requests.len())));
    let session = prepare(args, s)?;
    if !confirm(args, session.runs_per_type(), " for each type of task")? {
        return Ok(false);
    }
    println!();
    let mut spent = 0.0;
    let mut groups: Vec<(Kind, Vec<&str>)> = Vec::new();
    for request in requests {
        if spent >= args.max_usd {
            bail!("the money limit was reached while sorting requests");
        }
        let (kind, cost) = session.author().classify(request)?;
        spent += cost;
        println!("  {}  {request}", s.dim(&report::kind_label(&kind)));
        match groups.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, list)) => list.push(request),
            None => groups.push((kind, vec![request])),
        }
    }
    // The most common work comes first, in case the money runs out.
    groups.sort_by_key(|(_, list)| std::cmp::Reverse(list.len()));
    let mut lines = Vec::new();
    for (kind, list) in groups {
        let label = report::kind_label(&kind);
        let advice = if process::stopped() || spent >= args.max_usd {
            None
        } else {
            println!("\n  {}", s.bold(&label));
            let out = args.out.join(format!("{}-{}", kind.name, kind.language.label().to_lowercase()));
            match session.benchmark(&list.join("\n"), kind, 0.0, args.max_usd - spent, &out) {
                Ok(answer) => {
                    spent += answer.spent;
                    answer.advice
                }
                Err(e) => {
                    println!("  {} {e:#}", s.bad("✗"));
                    None
                }
            }
        };
        lines.push(report::MapLine { label, requests: list.len(), advice });
    }
    println!("\n  {}\n", s.bold("What to use for your work"));
    let width = lines.iter().map(|l| l.label.len()).max().unwrap_or(0);
    for report::MapLine { label, requests: count, advice } in &lines {
        let (models, place) = match advice {
            Some(a) => (s.good(&report::models(&a.setup)), report::harnesses(&a.setup)),
            None => (s.warn("no answer yet"), String::new()),
        };
        println!("  {label:<width$}  {count:>2}×  {models}  {}", s.dim(&place));
    }
    std::fs::create_dir_all(&args.out)?;
    let path = args.out.join("map.md");
    std::fs::write(&path, report::map_table(&lines))?;
    let page = args.out.join("map.html");
    std::fs::write(&page, report::map_html(&lines, spent))?;
    println!(
        "\n  {}\n  Spent about {}. Report: {}\n",
        s.dim(report::HINT),
        report::usd(spent),
        page.display()
    );
    Ok(lines.iter().any(|l| l.advice.is_some()))
}

fn demo(out: &Path, s: &Style) -> Result<bool> {
    let numbers = [
        ("111111", 0.0, 0.42, 95.0),
        ("110101", 0.0, 0.17, 80.0),
        ("111111", 0.09, 0.15, 120.0),
        ("110101", 0.0, 0.12, 70.0),
        ("111110", 0.08, 0.13, 105.0),
    ];
    let rows: Vec<Row> = CLAUDE_SETUPS
        .iter()
        .zip(numbers)
        .map(|(id, (results, plan, work, seconds))| Row {
            setup: (*id).to_owned(),
            results: results.chars().map(|c| c == '1').collect(),
            complete: true,
            plan_usd: Some(plan),
            work_usd: Some(work),
            seconds,
        })
        .collect();
    let spent = 0.5 + rows.iter().filter_map(Row::cost).sum::<f64>() * 6.0;
    let report = Report {
        demo: true,
        request: "Fix bugs in my Telegram bot".into(),
        kind: Kind { name: "bug-fix".into(), language: Language::Python },
        advice: bench::recommend(&rows, spent),
        spent_usd: spent,
        rows,
        tasks: vec![],
        runs: vec![],
    };
    println!("\n  {}", s.warn("Demo with simulated numbers, not a measurement."));
    report::save(&report, out)?;
    report::print(&report, s);
    println!("  Report: {}\n", out.join("report.html").display());
    Ok(true)
}

fn doctor(s: &Style) -> bool {
    println!();
    let mut ok = true;
    for (tool, needed, why) in [
        ("git", true, "makes a clean folder for each run"),
        ("python3", true, "checks Python tasks"),
        ("devin", false, "writes the tasks and runs Devin setups"),
        ("claude", false, "writes the tasks and runs Claude Code setups"),
        ("pi", false, "runs Pi setups"),
        ("node", false, "checks JavaScript tasks"),
    ] {
        let found = which::which(tool).is_ok();
        ok &= found || !needed;
        let mark = if found {
            s.good("✓")
        } else if needed {
            s.bad("✗")
        } else {
            s.warn("-")
        };
        let state = if found {
            ""
        } else if needed {
            ", missing"
        } else {
            ", missing but optional"
        };
        println!("  {mark} {tool:<8} {}{state}", s.dim(why));
    }
    let mut signed_in = false;
    for (tool, name) in [("devin", "Devin"), ("claude", "Claude Code")] {
        if which::which(tool).is_err() {
            continue;
        }
        let output = std::process::Command::new(tool).args(["auth", "status"]).output();
        // Devin exits with 0 even when nobody is signed in.
        let yes = output.is_ok_and(|o| {
            o.status.success()
                && !String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).contains("Not logged in")
        });
        signed_in |= yes;
        let (mark, not) = if yes { (s.good("✓"), "") } else { (s.warn("-"), "not ") };
        println!("  {mark} {name} is {not}signed in");
    }
    if !signed_in {
        println!("  {} Sign in to Devin or Claude Code first", s.bad("✗"));
    }
    ok &= signed_in;
    println!();
    ok
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let style = Style::detect();
    let _ = ctrlc::set_handler(|| process::STOP.store(true, Ordering::Relaxed));
    let result = match &cli.command {
        Command::Advise { request, options } => advise(request, options, &style),
        Command::Map { file, options } => map(file, options, &style),
        Command::Demo { out } => demo(out, &style),
        Command::Doctor => Ok(doctor(&style)),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("\n  Error: {e:#}\n");
            ExitCode::from(2)
        }
    }
}
