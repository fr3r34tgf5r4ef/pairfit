use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::process;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Harness {
    Claude,
    Devin,
    Pi,
}

impl Harness {
    pub fn label(self) -> &'static str {
        match self {
            Harness::Claude => "Claude Code",
            Harness::Devin => "Devin",
            Harness::Pi => "Pi",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Step {
    pub harness: Harness,
    pub model: String,
}

/// One model that does everything, or a planner and a worker.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Setup {
    pub id: String,
    pub planner: Option<Step>,
    pub worker: Step,
}

impl Setup {
    pub fn parse(text: &str) -> Result<Self> {
        let mut steps = Vec::new();
        for part in text.split('>') {
            let step = match part.trim().split_once(':') {
                Some(("claude", m)) if !m.is_empty() => (Harness::Claude, m),
                Some(("devin", m)) if !m.is_empty() => (Harness::Devin, m),
                Some(("pi", m)) if !m.is_empty() => (Harness::Pi, m),
                _ => bail!(
                    "bad setup '{text}': use devin:MODEL, claude:MODEL or pi:PROVIDER/MODEL, and 'planner>worker' for a pair"
                ),
            };
            steps.push(Step { harness: step.0, model: step.1.to_owned() });
        }
        if steps.len() > 2 {
            bail!("bad setup '{text}': at most two steps");
        }
        let id = text.split('>').map(str::trim).collect::<Vec<_>>().join(">");
        let worker = steps.pop().expect("split gives at least one part");
        Ok(Setup { id, planner: steps.pop(), worker })
    }

    pub fn uses(&self, harness: Harness) -> bool {
        self.worker.harness == harness || self.planner.as_ref().is_some_and(|p| p.harness == harness)
    }

    pub fn models(&self) -> String {
        match &self.planner {
            Some(p) => format!("{} → {}", model_name(&p.model), model_name(&self.worker.model)),
            None => model_name(&self.worker.model),
        }
    }

    pub fn harnesses(&self) -> String {
        match &self.planner {
            Some(p) if p.harness != self.worker.harness => {
                format!("{} → {}", p.harness.label(), self.worker.harness.label())
            }
            _ => self.worker.harness.label().to_owned(),
        }
    }
}

/// "anthropic/claude-opus-5-6:high" becomes "Opus 5.6 (high)".
pub fn model_name(id: &str) -> String {
    let short = id.rsplit('/').next().unwrap_or(id);
    let (short, effort) = match short.split_once(':') {
        Some((s, e)) => (s, format!(" ({e})")),
        None => (short, String::new()),
    };
    let mut name = String::new();
    let mut after_number = false;
    for part in short.strip_prefix("claude-").unwrap_or(short).split('-') {
        let number = !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
        if !name.is_empty() {
            name.push(if number && after_number { '.' } else { ' ' });
        }
        if ["gpt", "swe", "glm"].contains(&part) {
            name.push_str(&part.to_uppercase());
        } else {
            let mut chars = part.chars();
            name.extend(chars.next().map(|c| c.to_ascii_uppercase()));
            name.push_str(chars.as_str());
        }
        after_number = number;
    }
    name + &effort
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Ok,
    /// The agent hit the time or money limit.
    Limit,
    /// Sign-in, network or setup problem: says nothing about the model.
    Error,
}

pub struct Reply {
    pub outcome: Outcome,
    pub cost: Option<f64>,
    pub text: String,
    pub data: Option<Value>,
    pub note: String,
}

/// Dollars per million tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Price {
    input: f64,
    cache_read: f64,
    cache_write: f64,
    output: f64,
}

/// Read "MODEL=INPUT/CACHE_READ/CACHE_WRITE/OUTPUT", or "MODEL=0" for a free model.
pub fn parse_price(text: &str) -> Result<(String, Price)> {
    let bad = || format!("bad price '{text}': use MODEL=INPUT/CACHE_READ/CACHE_WRITE/OUTPUT or MODEL=0");
    let (model, numbers) = text.rsplit_once('=').with_context(bad)?;
    let numbers: Vec<f64> = numbers.split('/').map(str::parse).collect::<Result<_, _>>().with_context(bad)?;
    if model.is_empty() || numbers.iter().any(|n| !n.is_finite() || *n < 0.0) {
        bail!(bad());
    }
    let price = match numbers[..] {
        [0.0] => Price::default(),
        [input, cache_read, cache_write, output] => Price { input, cache_read, cache_write, output },
        _ => bail!(bad()),
    };
    Ok((model.to_owned(), price))
}

pub struct Agents {
    pub devin: String,
    pub prices: Vec<(String, Price)>,
    pub claude: String,
    pub pi: String,
    pub timeout: Duration,
    pub max_step_usd: f64,
}

impl Agents {
    pub fn call(
        &self,
        step: &Step,
        prompt: &str,
        cwd: &Path,
        read_only: bool,
        schema: Option<&Value>,
    ) -> Result<Reply> {
        if step.harness == Harness::Devin {
            return self.call_devin(&step.model, prompt, cwd, read_only, schema);
        }
        let cmd = match step.harness {
            Harness::Claude => self.claude_command(&step.model, read_only, schema),
            _ => self.pi_command(&step.model, read_only),
        };
        let out = process::run(&cmd, cwd, prompt, self.timeout)?;
        let events: Vec<Value> =
            out.stdout.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        let (mut reply, failed) = match step.harness {
            Harness::Claude => read_claude(&events),
            _ => read_pi(&events),
        };
        if out.code.is_none() {
            reply.outcome = Outcome::Limit;
            reply.note = "time limit".into();
        } else if reply.outcome != Outcome::Limit && (failed || out.code != Some(0)) {
            reply.outcome = Outcome::Error;
            let note = [&reply.note, &reply.text, &out.stderr]
                .into_iter()
                .map(|s| s.trim())
                .find(|s| !s.is_empty())
                .unwrap_or("no answer from the agent");
            reply.note = note.chars().take(300).collect();
        }
        Ok(reply)
    }

    fn call_devin(
        &self,
        model: &str,
        prompt: &str,
        cwd: &Path,
        read_only: bool,
        schema: Option<&Value>,
    ) -> Result<Reply> {
        let dir = tempfile::Builder::new().prefix("pairfit-devin-").tempdir()?;
        let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let mut prompt = prompt.to_owned();
        if let Some(schema) = schema {
            prompt += &format!("\n\nReply with only one JSON object that matches this schema:\n{schema}");
        }
        // Rules, skills and servers from other tools would make runs differ between machines.
        let imports = [
            "agents_standard",
            "cursor",
            "windsurf",
            "claude",
            "copilot",
            "codex",
            "kiro",
            "opencode",
            "zed",
            "cloud",
        ];
        let deny: &[&str] = if read_only { &["edit", "write", "exec"] } else { &[] };
        let config = json!({
            "auto_update": false,
            "permissions": {"deny": deny},
            "read_config_from": imports.iter().map(|name| ((*name).to_owned(), json!(false)))
                .collect::<serde_json::Map<_, _>>(),
        });
        fs::write(path("prompt.txt"), prompt)?;
        fs::write(path("config.json"), config.to_string())?;
        let cmd = strings(&[
            &self.devin,
            "-p",
            "--prompt-file",
            &path("prompt.txt"),
            "--config",
            &path("config.json"),
            "--export",
            &path("run.json"),
            "--model",
            model,
            "--permission-mode",
            if read_only { "normal" } else { "dangerous" },
            "--respect-workspace-trust",
            "false",
        ]);
        let out = process::run(&cmd, cwd, "", self.timeout)?;
        let run: Value = fs::read_to_string(path("run.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let price = self.prices.iter().find(|(name, _)| name == model).map(|(_, price)| *price);
        let text = out.stdout.trim().to_owned();
        let (outcome, note) = match out.code {
            None => (Outcome::Limit, "time limit".to_owned()),
            Some(0) if !text.is_empty() => (Outcome::Ok, String::new()),
            _ => {
                let note = [out.stderr.trim(), &text].into_iter().find(|s| !s.is_empty());
                (Outcome::Error, note.unwrap_or("no answer from Devin").chars().take(300).collect())
            }
        };
        let data = schema.and_then(|_| {
            let (start, end) = (text.find('{')?, text.rfind('}')?);
            serde_json::from_str(text.get(start..=end)?).ok()
        });
        Ok(Reply { outcome, cost: devin_cost(&run, price), text, data, note })
    }

    fn claude_command(&self, model: &str, read_only: bool, schema: Option<&Value>) -> Vec<String> {
        let tools = if read_only { "Read,Glob,Grep" } else { "Read,Glob,Grep,Edit,Write,Bash" };
        let budget = self.max_step_usd.to_string();
        let mut cmd = strings(&[
            &self.claude,
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--model",
            model,
            "--tools",
            tools,
            "--allowedTools",
            tools,
            "--setting-sources",
            "project",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--permission-mode",
            "acceptEdits",
            "--max-budget-usd",
            &budget,
        ]);
        if let Some(schema) = schema {
            cmd.extend(["--json-schema".to_owned(), schema.to_string()]);
        }
        cmd
    }

    fn pi_command(&self, model: &str, read_only: bool) -> Vec<String> {
        let tools = if read_only { "read,grep,find,ls" } else { "read,grep,find,ls,edit,write,bash" };
        strings(&[
            &self.pi,
            "-p",
            "--mode",
            "json",
            "--no-session",
            "--no-extensions",
            "--no-skills",
            "--no-context-files",
            "--no-mcp",
            "--no-approve",
            "--model",
            model,
            "--tools",
            tools,
        ])
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

/// Cost of a Devin run: the reported dollars, or tokens times the price the user gave.
fn devin_cost(run: &Value, price: Option<Price>) -> Option<f64> {
    let steps = || run["steps"].as_array().into_iter().flatten();
    let reported = run["final_metrics"]["total_cost_usd"]
        .as_f64()
        .or_else(|| steps().filter_map(|s| s["metrics"]["cost_usd"].as_f64()).reduce(|a, b| a + b));
    // Zero can mean "free" or "not reported", so it does not count as an answer.
    if let Some(usd) = reported.filter(|usd| *usd > 0.0) {
        return Some(usd);
    }
    let price = price?;
    if price == Price::default() {
        return Some(0.0);
    }
    let mut total = None;
    for step in steps() {
        let number = |v: &Value| v.as_f64().unwrap_or(0.0);
        let (own, standard) = (&step["metadata"]["metrics"], &step["metrics"]);
        let (input, read, write, output) = if own.is_object() {
            let read = number(&own["cache_read_tokens"]);
            let write = number(&own["cache_creation_tokens"]);
            let input = number(&own["input_tokens"]);
            let model = step["metadata"]["generation_model"].as_str().or(run["agent"]["model_name"].as_str());
            // Claude counts cached tokens apart from the input; other models count them inside it.
            let apart = model.is_some_and(|m| m.to_lowercase().contains("claude"));
            (if apart { input } else { input - read - write }, read, write, number(&own["output_tokens"]))
        } else if standard.is_object() {
            let read = number(&standard["cached_tokens"]);
            let write = number(&standard["extra"]["cache_creation_input_tokens"]);
            let output = number(&standard["completion_tokens"]);
            (number(&standard["prompt_tokens"]) - read - write, read, write, output)
        } else {
            continue;
        };
        let usd = input.max(0.0) * price.input
            + read * price.cache_read
            + write * price.cache_write
            + output * price.output;
        *total.get_or_insert(0.0) += usd / 1e6;
    }
    total
}

fn read_claude(events: &[Value]) -> (Reply, bool) {
    let result = events.iter().rfind(|e| e["type"] == "result").unwrap_or(&Value::Null);
    let limit = matches!(result["subtype"].as_str(), Some("error_max_budget_usd" | "error_max_turns"));
    let reply = Reply {
        outcome: if limit { Outcome::Limit } else { Outcome::Ok },
        cost: result["total_cost_usd"].as_f64(),
        text: result["result"].as_str().unwrap_or_default().to_owned(),
        data: result.get("structured_output").filter(|v| !v.is_null()).cloned(),
        note: if limit { "money limit".into() } else { String::new() },
    };
    let failed = result.is_null() || result["is_error"] == true;
    (reply, failed)
}

fn read_pi(events: &[Value]) -> (Reply, bool) {
    let replies: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == "message_end" && e["message"]["role"] == "assistant")
        .map(|e| &e["message"])
        .collect();
    let last = replies.last().copied().unwrap_or(&Value::Null);
    let text: Vec<&str> =
        last["content"].as_array().into_iter().flatten().filter_map(|block| block["text"].as_str()).collect();
    let reply = Reply {
        outcome: Outcome::Ok,
        cost: replies
            .iter()
            .map(|m| m["usage"]["cost"]["total"].as_f64())
            .reduce(|a, b| Some(a? + b?))
            .flatten(),
        text: text.join("\n"),
        data: None,
        note: last["errorMessage"].as_str().unwrap_or_default().to_owned(),
    };
    // Pi can exit with 0 after an API error, so the last reply decides.
    let failed = last.is_null() || matches!(last["stopReason"].as_str(), Some("error" | "aborted"));
    (reply, failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for (id, name) in [
            ("opus", "Opus"),
            ("anthropic/claude-opus-5-6:high", "Opus 5.6 (high)"),
            ("openai/gpt-6.2-sol", "GPT 6.2 Sol"),
        ] {
            assert_eq!(model_name(id), name);
        }
    }

    #[test]
    fn devin_costs() {
        let price = parse_price("opus=10/1/20/100").unwrap().1;
        let reported = json!({"final_metrics": {"total_cost_usd": 0.25}});
        assert_eq!(devin_cost(&reported, Some(price)), Some(0.25));
        let tokens = |model: &str| {
            json!({"steps": [{"source": "user"}, {"metadata": {"generation_model": model, "metrics": {
                "input_tokens": 1_000_000, "cache_read_tokens": 500_000, "output_tokens": 100_000}}}]})
        };
        assert_eq!(devin_cost(&tokens("claude-opus"), Some(price)), Some(20.5));
        assert_eq!(devin_cost(&tokens("gpt"), Some(price)), Some(15.5));
        let standard = json!({"steps": [{"metrics": {"prompt_tokens": 1_000_000, "cached_tokens": 500_000,
            "completion_tokens": 100_000}}]});
        assert_eq!(devin_cost(&standard, Some(price)), Some(15.5));
        assert_eq!(devin_cost(&tokens("gpt"), None), None);
        assert_eq!(devin_cost(&json!({}), Some(price)), None);
        assert_eq!(devin_cost(&json!({}), Some(parse_price("swe=0").unwrap().1)), Some(0.0));
        for bad in ["opus", "opus=1", "opus=1/2/3", "opus=-1/0/0/0", "=0", "opus=NaN/0/0/0"] {
            assert!(parse_price(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn setups() {
        let s = Setup::parse("claude:opus > pi:openai/gpt-6.2-sol").unwrap();
        assert_eq!(s.id, "claude:opus>pi:openai/gpt-6.2-sol");
        assert_eq!(s.models(), "Opus → GPT 6.2 Sol");
        assert_eq!(s.harnesses(), "Claude Code → Pi");
        for bad in ["codex:x", "claude", "claude:", "", "claude:a>claude:b>claude:c"] {
            assert!(Setup::parse(bad).is_err(), "{bad}");
        }
    }
}
