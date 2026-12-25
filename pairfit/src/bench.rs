use std::collections::HashMap;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::agent::{Agents, Outcome, Setup, Step};
use crate::process;
use crate::tasks::{self, Language, Task};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pass,
    Fail,
    Error,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
    pub setup: String,
    pub task: String,
    pub status: Status,
    /// API price of each step. `None` when the harness did not report it.
    pub plan_usd: Option<f64>,
    pub work_usd: Option<f64>,
    pub seconds: f64,
    pub note: String,
}

fn step(
    run: &mut Run,
    agents: &Agents,
    step: &Step,
    prompt: &str,
    dir: &std::path::Path,
    planning: bool,
) -> Result<Option<String>> {
    let reply = agents.call(step, prompt, dir, planning, None)?;
    *(if planning { &mut run.plan_usd } else { &mut run.work_usd }) = reply.cost;
    if reply.outcome == Outcome::Ok {
        return Ok(Some(reply.text));
    }
    run.status = if reply.outcome == Outcome::Limit { Status::Fail } else { Status::Error };
    run.note = reply.note;
    Ok(None)
}

pub fn run_one(
    setup: &Setup,
    task: &Task,
    language: Language,
    agents: &Agents,
    check_limit: Duration,
) -> Result<Run> {
    let mut run = Run {
        setup: setup.id.clone(),
        task: task.name.clone(),
        status: Status::Error,
        plan_usd: Some(0.0),
        work_usd: Some(0.0),
        seconds: 0.0,
        note: String::new(),
    };
    let dir = tasks::temp_dir()?;
    tasks::write_files(dir.path(), &task.files)?;
    process::run(&["git", "init", "-q"].map(str::to_owned), dir.path(), "", Duration::from_secs(20))?;
    let start = Instant::now();
    let mut prompt = task.prompt.clone();
    let mut going = true;
    if let Some(planner) = &setup.planner {
        let ask = format!(
            "Plan this coding task for another engineer. Read the files, but do not change anything.
Reply with a short plan: the cause or design, the files to change, the exact edits, and edge cases.

Task:
{prompt}"
        );
        match step(&mut run, agents, planner, &ask, dir.path(), true)? {
            Some(plan) => {
                prompt = format!(
                    "Do this coding task. A senior engineer wrote the plan below. Follow it unless it is wrong.

Task:
{prompt}

Plan:
{plan}"
                );
            }
            None => going = false,
        }
    }
    if going {
        going = step(&mut run, agents, &setup.worker, &prompt, dir.path(), false)?.is_some();
    }
    run.seconds = start.elapsed().as_secs_f64();
    if going {
        let passed = tasks::passes(task, language, dir.path(), check_limit)?;
        run.status = if passed { Status::Pass } else { Status::Fail };
    }
    Ok(run)
}

pub struct Limits {
    pub rounds: usize,
    pub jobs: usize,
    pub max_usd: f64,
    pub check: Duration,
}

struct State {
    next: usize,
    spent: f64,
    broken: HashMap<String, usize>,
    runs: Vec<Run>,
    error: Option<anyhow::Error>,
}

/// Run every setup on every task. Returns the runs and the total spent.
pub fn run_all(
    setups: &[Setup],
    tasks: &[Task],
    language: Language,
    agents: &Agents,
    limits: &Limits,
    spent: f64,
    log: impl Fn(usize, usize, &Setup, &Run) + Sync,
) -> Result<(Vec<Run>, f64)> {
    let mut plan = Vec::new();
    for _ in 0..limits.rounds {
        for task in tasks {
            let mut order: Vec<&Setup> = setups.iter().collect();
            fastrand::shuffle(&mut order);
            plan.extend(order.into_iter().map(|s| (s, task)));
        }
    }
    let state = Mutex::new(State { next: 0, spent, broken: HashMap::new(), runs: Vec::new(), error: None });
    thread::scope(|scope| {
        for _ in 0..limits.jobs {
            scope.spawn(|| {
                loop {
                    let (setup, task) = {
                        let mut s = state.lock().expect("no panics while locked");
                        if process::stopped() || s.error.is_some() || s.spent >= limits.max_usd {
                            return;
                        }
                        let Some(&(setup, task)) = plan.get(s.next) else { return };
                        s.next += 1;
                        // Two setup errors mean the rest would fail the same way.
                        if s.broken.get(&setup.id).is_some_and(|n| *n >= 2) {
                            continue;
                        }
                        (setup, task)
                    };
                    let result = run_one(setup, task, language, agents, limits.check);
                    let mut s = state.lock().expect("no panics while locked");
                    match result {
                        Ok(run) => {
                            s.spent += run.plan_usd.unwrap_or(0.0) + run.work_usd.unwrap_or(0.0);
                            if run.status == Status::Error {
                                *s.broken.entry(setup.id.clone()).or_default() += 1;
                            }
                            s.runs.push(run);
                            log(s.runs.len(), plan.len(), setup, s.runs.last().expect("just pushed"));
                        }
                        Err(_) if process::stopped() => return,
                        Err(e) => s.error = Some(e),
                    }
                }
            });
        }
    });
    let state = state.into_inner().expect("no panics while locked");
    match state.error {
        Some(e) => Err(e),
        None => Ok((state.runs, state.spent)),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Row {
    pub setup: String,
    /// One entry per valid run.
    pub results: Vec<bool>,
    pub complete: bool,
    /// Mean cost per task.
    pub plan_usd: Option<f64>,
    pub work_usd: Option<f64>,
    pub seconds: f64,
}

impl Row {
    pub fn passed(&self) -> usize {
        self.results.iter().filter(|p| **p).count()
    }

    pub fn cost(&self) -> Option<f64> {
        Some(self.plan_usd? + self.work_usd?)
    }
}

pub fn summarize(setups: &[Setup], tasks: &[Task], rounds: usize, runs: &[Run]) -> Vec<Row> {
    setups
        .iter()
        .map(|setup| {
            let mut mine: Vec<&Run> =
                runs.iter().filter(|r| r.setup == setup.id && r.status != Status::Error).collect();
            mine.sort_by_key(|r| tasks.iter().position(|t| t.name == r.task));
            let mean = |values: Vec<f64>| values.iter().sum::<f64>() / values.len().max(1) as f64;
            let cost = |get: fn(&Run) -> Option<f64>| {
                mine.iter().map(|r| get(r)).collect::<Option<Vec<f64>>>().filter(|v| !v.is_empty()).map(mean)
            };
            Row {
                setup: setup.id.clone(),
                results: mine.iter().map(|r| r.status == Status::Pass).collect(),
                complete: mine.len() == tasks.len() * rounds,
                plan_usd: cost(|r| r.plan_usd),
                work_usd: cost(|r| r.work_usd),
                seconds: mean(mine.iter().map(|r| r.seconds).collect()),
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Advice {
    pub setup: String,
    pub passed: usize,
    pub runs: usize,
    pub usd: f64,
    /// The part of `usd` that went to planning.
    #[serde(default)]
    pub plan_usd: f64,
    pub baseline: String,
    /// How much less a task costs than with the baseline.
    pub saving: Option<f64>,
    /// Similar tasks needed before the saving covers the benchmark.
    pub payback: Option<u64>,
}

/// The cheapest setup among those that passed the most runs.
pub fn recommend(rows: &[Row], spent: f64) -> Option<Advice> {
    let ready: Vec<(&Row, f64)> =
        rows.iter().filter(|r| r.complete).filter_map(|r| Some((r, r.cost()?))).collect();
    let top = ready.iter().map(|(r, _)| r.passed()).max()?;
    if ready.len() < 2 || top == 0 {
        return None;
    }
    let (best, usd) = *ready.iter().filter(|(r, _)| r.passed() == top).min_by(|a, b| a.1.total_cmp(&b.1))?;
    let base = &rows[0];
    let saving = base.cost().filter(|_| base.complete).map(|c| c - usd).filter(|s| *s > 0.0);
    Some(Advice {
        setup: best.setup.clone(),
        passed: top,
        runs: best.results.len(),
        usd,
        plan_usd: best.plan_usd.unwrap_or(0.0),
        baseline: base.setup.clone(),
        saving,
        payback: saving.map(|s| (spent / s).ceil() as u64),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(setup: &str, passed: usize, usd: f64, complete: bool) -> Row {
        Row {
            setup: setup.into(),
            results: (0..3).map(|i| i < passed).collect(),
            complete,
            plan_usd: Some(0.0),
            work_usd: Some(usd),
            seconds: 1.0,
        }
    }

    #[test]
    fn cheapest_of_the_best() {
        let rows = [
            row("big", 3, 0.5, true),
            row("pair", 3, 0.3, true),
            row("small", 2, 0.1, true),
            row("half", 3, 0.01, false),
        ];
        let a = recommend(&rows, 1.1).unwrap();
        assert_eq!((a.setup.as_str(), a.payback), ("pair", Some(6)));
        assert_eq!(recommend(&[row("a", 0, 0.5, true), row("b", 0, 0.3, true)], 1.0), None);
        assert_eq!(recommend(&rows[..2], 1.0).unwrap().setup, "pair");
        let solo = recommend(&[row("big", 3, 0.2, true), row("pair", 3, 0.3, true)], 1.0).unwrap();
        assert_eq!((solo.setup.as_str(), solo.saving), ("big", None));
    }
}
