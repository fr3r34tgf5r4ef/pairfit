use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::agent::{Agents, Outcome, Step};
use crate::process;

const TYPES: [&str; 6] = ["bug-fix", "new-feature", "refactor", "write-tests", "data-processing", "other"];
const FORBIDDEN: [&str; 6] = [".git", ".claude", ".pi", ".agents", "agents.md", "claude.md"];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Python,
    Javascript,
}

impl Language {
    pub fn label(self) -> &'static str {
        match self {
            Language::Python => "Python",
            Language::Javascript => "JavaScript",
        }
    }

    pub fn command(self) -> [&'static str; 2] {
        match self {
            Language::Python => ["python3", "check.py"],
            Language::Javascript => ["node", "check.mjs"],
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Kind {
    #[serde(rename = "type")]
    pub name: String,
    pub language: Language,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct File {
    pub path: String,
    pub content: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Task {
    pub name: String,
    pub prompt: String,
    pub files: Vec<File>,
    pub check: String,
    pub solution: Vec<File>,
}

pub fn temp_dir() -> Result<TempDir> {
    tempfile::Builder::new().prefix("pairfit-").tempdir().context("could not make a temporary folder")
}

fn safe_path(text: &str) -> Result<PathBuf> {
    let path = PathBuf::from(text.replace('\\', "/"));
    let ok = !text.is_empty()
        && path.components().all(|c| match c {
            Component::Normal(p) => !FORBIDDEN.contains(&p.to_string_lossy().to_lowercase().as_str()),
            _ => false,
        });
    if !ok {
        bail!("unsafe path in a generated task: '{text}'");
    }
    Ok(path)
}

pub fn write_files(root: &Path, files: &[File]) -> Result<()> {
    for file in files {
        let target = root.join(safe_path(&file.path)?);
        fs::create_dir_all(target.parent().expect("inside root"))?;
        fs::write(target, &file.content)?;
    }
    Ok(())
}

/// Add the hidden check to the work folder and run it.
pub fn passes(task: &Task, language: Language, work: &Path, limit: Duration) -> Result<bool> {
    let command = language.command();
    let path = work.join(command[1]);
    // The agent may have left a link or a folder here. Never write through it.
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if meta.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    fs::write(&path, &task.check)?;
    let out = process::run(&command.map(str::to_owned), work, "", limit)?;
    Ok(out.code == Some(0))
}

/// A usable task fails before the reference solution and passes after it, twice.
pub fn validate(task: &Task, language: Language, limit: Duration) -> Result<()> {
    for solved in [false, true, true] {
        let dir = temp_dir()?;
        write_files(dir.path(), &task.files)?;
        if dir.path().join(language.command()[1]).exists() {
            bail!("the starting files contain the check");
        }
        if solved {
            write_files(dir.path(), &task.solution)?;
        }
        match (solved, passes(task, language, dir.path(), limit)?) {
            (false, true) => bail!("the check passes before any work"),
            (true, false) => bail!("the reference solution fails"),
            _ => {}
        }
    }
    Ok(())
}

pub struct Author<'a> {
    pub agents: &'a Agents,
    pub sorter: &'a Step,
    pub writer: &'a Step,
    pub check_limit: Duration,
}

impl Author<'_> {
    fn ask(&self, step: &Step, prompt: &str, schema: &Value, cwd: &Path) -> Result<(Value, f64)> {
        let reply = self.agents.call(step, prompt, cwd, true, Some(schema))?;
        match (reply.outcome, reply.data) {
            (Outcome::Ok, Some(data)) => Ok((data, reply.cost.unwrap_or(0.0))),
            _ => bail!(
                "could not prepare the benchmark: {}",
                if reply.note.is_empty() { "no structured answer" } else { &reply.note }
            ),
        }
    }

    pub fn classify(&self, request: &str) -> Result<(Kind, f64)> {
        let schema = json!({"type": "object", "required": ["type", "language"], "properties": {
            "type": {"enum": TYPES}, "language": {"enum": ["python", "javascript"]}}});
        let prompt =
            format!("Classify this coding task. Pick the closest language. Do not do the task.\n\n{request}");
        let dir = temp_dir()?;
        let (data, cost) = self.ask(self.sorter, &prompt, &schema, dir.path())?;
        Ok((serde_json::from_value(data).context("unexpected task type")?, cost))
    }

    pub fn write_tasks(
        &self,
        request: &str,
        kind: &Kind,
        count: usize,
        repo: Option<&Path>,
        mut log: impl FnMut(&str, Result<()>),
    ) -> Result<(Vec<Task>, f64)> {
        let files = json!({"type": "array", "items": {"type": "object", "required": ["path", "content"],
            "properties": {"path": {"type": "string"}, "content": {"type": "string"}}}});
        let schema = json!({"type": "object", "required": ["tasks"], "properties": {"tasks": {
            "type": "array", "items": {"type": "object",
            "required": ["name", "prompt", "files", "check", "solution"],
            "properties": {"name": {"type": "string"}, "prompt": {"type": "string"},
                "files": files, "check": {"type": "string"}, "solution": files}}}}});
        let mut prompt = format!(
            "Create {count} small coding tasks that test the same skills as the user's requests.
Type: {kind}. Language: {language}, standard library only.

For each task give:
- name: a short name
- prompt: what a user would ask. State every behavior the check tests. Do not mention the check.
- files: the starting files. They must not give away the answer.
- check: the full text of {check}, run in the task folder. It exits with 0 only if the work is correct.
- solution: full contents of the files that change in a correct solution.
The check must fail on the starting files and pass with the solution. Accept any correct
implementation. Make tasks realistic and different, with 1-4 files and some non-obvious edge cases.
Invent new tasks. Do not reuse problems from public benchmarks, tutorials or well-known repositories.

User's requests:
{request}",
            kind = kind.name,
            language = kind.language.label(),
            check = kind.language.command()[1],
        );
        let empty = temp_dir()?;
        let cwd = repo.unwrap_or(empty.path());
        if let Some(repo) = repo {
            let git = ["git", "log", "-20", "--format=%s"].map(str::to_owned);
            let commits = process::run(&git, repo, "", Duration::from_secs(10))?.stdout;
            prompt += &format!(
                "\n\nThe current folder is the user's project. Read a few files to match its style, \
                 but do not copy secrets or private data.\nRecent commits:\n{commits}"
            );
        }
        let (mut good, mut spent) = (Vec::new(), 0.0);
        for _ in 0..2 {
            let (data, cost) = self.ask(self.writer, &prompt, &schema, cwd)?;
            spent += cost;
            for value in data["tasks"].as_array().into_iter().flatten() {
                if good.len() == count {
                    break;
                }
                let name = value["name"].as_str().unwrap_or("unnamed").to_owned();
                let checked = serde_json::from_value::<Task>(value.clone())
                    .context("incomplete task")
                    .and_then(|t| validate(&t, kind.language, self.check_limit).map(|()| t));
                if process::stopped() {
                    bail!("stopped");
                }
                match checked {
                    Ok(task) => {
                        log(&name, Ok(()));
                        good.push(task);
                    }
                    Err(e) => log(&name, Err(e)),
                }
            }
            if good.len() == count {
                break;
            }
        }
        if good.is_empty() {
            bail!("no usable test task was made; describe your task in more detail");
        }
        Ok((good, spent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_paths() {
        for bad in
            ["", "../x", "/etc/x", "a/../../x", ".claude/settings.json", "sub/CLAUDE.md", "a\\..\\..\\x"]
        {
            assert!(safe_path(bad).is_err(), "{bad}");
        }
        assert!(safe_path("src/a.py").is_ok());
    }

    #[test]
    fn check_does_not_follow_links() {
        let dir = temp_dir().unwrap();
        let outside = dir.path().join("outside");
        let work = dir.path().join("work");
        fs::create_dir(&work).unwrap();
        fs::write(&outside, "keep").unwrap();
        std::os::unix::fs::symlink(&outside, work.join("check.py")).unwrap();
        let task = Task {
            name: String::new(),
            prompt: String::new(),
            files: vec![],
            check: "pass".into(),
            solution: vec![],
        };
        assert!(passes(&task, Language::Python, &work, Duration::from_secs(20)).unwrap());
        assert_eq!(fs::read_to_string(outside).unwrap(), "keep");
    }
}
