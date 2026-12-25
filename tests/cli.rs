use std::fs;
use std::process::{Command, Output, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

const AGENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_agent.py");
const PAIR: &str = "claude:strong>pi:x/cheap";

struct Bench {
    dir: TempDir,
    tasks: Value,
    mode: &'static str,
    setups: &'static [&'static str],
}

fn task(name: &str, broken: bool) -> Value {
    let file =
        |op: &str| json!([{"path": "m.py", "content": format!("def add(a, b):\n    return a {op} b\n")}]);
    json!({"name": name, "prompt": "Fix add() in <m.py>", "files": file(if broken { "-" } else { "+" }),
           "check": "from m import add\nassert add(2, 3) == 5\n", "solution": file("+")})
}

impl Bench {
    fn new() -> Self {
        Bench {
            dir: TempDir::new().unwrap(),
            tasks: json!({"tasks": [task("add", true), task("already-works", false)]}),
            mode: "",
            setups: &[
                "--with",
                "claude",
                "--setup",
                "claude:strong",
                "--setup",
                "claude:cheap",
                "--setup",
                PAIR,
            ],
        }
    }

    fn command(&self, extra: &[&str]) -> Command {
        self.start(&["advise", "fix my bot"], extra)
    }

    fn start(&self, what: &[&str], extra: &[&str]) -> Command {
        let path = |name: &str| self.dir.path().join(name);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pairfit"));
        cmd.args(what)
            .args(["--yes", "--tasks", "1", "--claude", AGENT, "--pi", AGENT, "--devin", AGENT])
            .args(self.setups)
            .arg("--cache")
            .arg(path("cache.json"))
            .arg("--out")
            .arg(path("out"))
            .args(extra)
            .env("FAKE_LOG", path("log"))
            .env("FAKE_TASKS", self.tasks.to_string())
            .env("FAKE_MODE", self.mode)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn run(&self, extra: &[&str]) -> Output {
        self.command(extra).output().unwrap()
    }

    fn results(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.dir.path().join("out/results.json")).unwrap()).unwrap()
    }

    fn calls(&self) -> usize {
        fs::read_to_string(self.dir.path().join("log")).unwrap().lines().count()
    }
}

fn row<'a>(results: &'a Value, setup: &str) -> &'a Value {
    results["rows"].as_array().unwrap().iter().find(|r| r["setup"] == setup).unwrap()
}

#[test]
fn compares_one_model_with_a_pair() {
    let b = Bench::new();
    let out = b.run(&[]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let results = b.results();
    assert_eq!(row(&results, "claude:cheap")["results"], json!([false]));
    let pair = row(&results, PAIR);
    assert_eq!(
        (&pair["results"], &pair["plan_usd"], &pair["work_usd"]),
        (&json!([true]), &json!(0.5), &json!(0.1))
    );
    assert_eq!(results["advice"]["setup"], "claude:strong");
    assert_eq!(results["tasks"].as_array().unwrap().len(), 1);
    let html = fs::read_to_string(b.dir.path().join("out/report.html")).unwrap();
    assert!(html.contains("Fix add() in &lt;m.py&gt;") && !html.contains("{{"));
}

#[test]
fn devin_alone_is_enough() {
    let mut b = Bench::new();
    b.setups = &["--setup", "devin:strong", "--setup", "devin:cheap", "--setup", "devin:strong>devin:cheap"];
    let out = b.run(&["--price", "strong=2/0/0/0", "--price", "cheap=0"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let results = b.results();
    let pair = row(&results, "devin:strong>devin:cheap");
    assert_eq!(
        (&pair["results"], &pair["plan_usd"], &pair["work_usd"]),
        (&json!([true]), &json!(2.0), &json!(0.0))
    );
    assert_eq!(row(&results, "devin:cheap")["results"], json!([false]));
    assert!(fs::read_to_string(b.dir.path().join("log")).unwrap().lines().all(|l| l.starts_with("devin ")));

    let out = b.run(&["--fresh"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("Use --price"));
    b.mode = "devin-error";
    let out = b.run(&["--fresh"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("Login canceled"));
}

#[test]
fn maps_past_requests_by_type() {
    let b = Bench::new();
    let list = b.dir.path().join("requests.txt");
    fs::write(&list, "# mine\ntidy the parser\nfix login\n\nfix the date bug\n").unwrap();
    let map = ["map", list.to_str().unwrap()];
    let out = b.start(&map, &[]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let table = fs::read_to_string(b.dir.path().join("out/map.md")).unwrap();
    let rows: Vec<&str> = table.lines().skip(2).collect();
    assert_eq!(rows.len(), 2);
    assert!(rows[0].starts_with("| Bug fix, Python | 2 | Strong | Claude Code | 1/1 |"), "{table}");
    assert!(rows[1].starts_with("| Refactor, Python | 1 | Strong |"), "{table}");
    assert!(b.dir.path().join("out/bug-fix-python/report.html").exists());
    let page = fs::read_to_string(b.dir.path().join("out/map.html")).unwrap();
    assert!(page.contains("Bug fix, Python") && page.contains("2 requests") && !page.contains("{{"));

    fs::write(&list, "\n").unwrap();
    assert_eq!(b.start(&map, &[]).output().unwrap().status.code(), Some(2));
}

#[test]
fn saved_result_skips_the_benchmark() {
    let b = Bench::new();
    b.run(&[]);
    let before = b.calls();
    let out = b.run(&[]);
    assert!(out.status.success());
    assert_eq!(b.calls(), before + 1);
    assert!(String::from_utf8_lossy(&out.stdout).contains("Saved result"));
    b.run(&["--fresh"]);
    assert_eq!(b.calls(), before * 2 + 1);
}

#[test]
fn broken_tasks_are_rejected() {
    let mut b = Bench::new();
    b.tasks = json!({"tasks": [task("already-works", false), {"name": "half"}]});
    let out = b.run(&[]);
    assert_eq!(out.status.code(), Some(2));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("the check passes before any work") && text.contains("half: incomplete task"),
        "{text}"
    );
}

#[test]
fn pi_error_with_exit_zero_is_not_a_failed_task() {
    let mut b = Bench::new();
    b.mode = "pi-error";
    b.run(&[]);
    let results = b.results();
    let run = results["runs"].as_array().unwrap().iter().find(|r| r["setup"] == PAIR).unwrap();
    assert_eq!((&run["status"], &run["note"]), (&json!("error"), &json!("401 bad key")));
    assert_eq!(row(&results, PAIR)["complete"], false);
    assert!(!b.dir.path().join("cache.json").exists());
}

#[test]
fn limits_stop_work() {
    let mut b = Bench::new();
    b.run(&["--max-usd", "0.01"]);
    assert_eq!(b.results()["runs"], json!([]));
    b.mode = "slow";
    let start = Instant::now();
    b.run(&["--timeout", "1"]);
    assert!(start.elapsed() < Duration::from_secs(30));
    let results = b.results();
    assert!(
        results["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] == "fail" && r["note"] == "time limit")
    );
}

#[test]
fn ctrl_c_stops_agents_and_saves() {
    let mut b = Bench::new();
    b.mode = "slow";
    let mut child = b.command(&[]).spawn().unwrap();
    let start = Instant::now();
    while fs::read_to_string(b.dir.path().join("log")).map_or(0, |t| t.lines().count()) < 4 {
        assert!(start.elapsed() < Duration::from_secs(30));
        sleep(Duration::from_millis(50));
    }
    Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1));
    assert!(start.elapsed() < Duration::from_secs(40));
    assert!(b.results()["advice"].is_null());
}
