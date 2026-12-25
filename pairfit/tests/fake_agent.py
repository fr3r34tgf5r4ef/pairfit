#!/usr/bin/env python3
"""Stands in for Claude Code and Pi. "strong" solves the task; "cheap" needs a plan."""
import json
import os
import sys
import time
from pathlib import Path

args = sys.argv
devin = "--prompt-file" in args
prompt = Path(args[args.index("--prompt-file") + 1]).read_text() if devin else sys.stdin.read()
model = args[args.index("--model") + 1].split("/")[-1]
pi = "--mode" in args
mode = os.environ.get("FAKE_MODE", "")
with open(os.environ["FAKE_LOG"], "a") as log:
    log.write(f"{'devin' if devin else 'pi' if pi else 'claude'} {model}\n")
assert not Path("check.py").exists(), "the check leaked"

data, text, cost = None, "done", {"strong": 0.5, "cheap": 0.1}.get(model, 0.01)
if "--json-schema" in args:
    schema = json.loads(args[args.index("--json-schema") + 1])
    if "tasks" in schema["properties"]:
        data = json.loads(os.environ["FAKE_TASKS"])
    else:
        data = {"type": "refactor" if "tidy" in prompt else "bug-fix", "language": "python"}
elif devin and '"tasks"' in prompt:
    text = "Here it is:\n```json\n" + os.environ["FAKE_TASKS"] + "\n```"
elif devin and "Classify" in prompt:
    text = '{"type": "bug-fix", "language": "python"}'
elif prompt.startswith("Plan this"):
    if devin:
        config = json.loads(Path(args[args.index("--config") + 1]).read_text())
        assert {"edit", "write", "exec"} <= set(config["permissions"]["deny"])
    else:
        assert "bash" not in args[args.index("--tools") + 1].lower()
    text = "PLAN: use plus"
elif mode == "slow":
    time.sleep(60)
elif model == "strong" or "PLAN: use plus" in prompt:
    Path("m.py").write_text("def add(a, b):\n    return a + b\n")

if devin:
    if mode == "devin-error":
        sys.exit("Error: Login canceled")
    run = {"steps": [{"metrics": {"prompt_tokens": 1000000, "completion_tokens": 0}}]}
    Path(args[args.index("--export") + 1]).write_text(json.dumps(run))
    print(text)
elif pi:
    bad = mode == "pi-error"
    print(json.dumps({"type": "message_end", "message": {
        "role": "assistant", "content": [{"type": "text", "text": text}],
        "stopReason": "error" if bad else "stop", "errorMessage": "401 bad key" if bad else None,
        "usage": {"cost": {"total": 0 if bad else cost}}}}))
else:
    print(json.dumps({"type": "result", "subtype": "success", "is_error": False,
                      "result": text, "structured_output": data, "total_cost_usd": cost}))
