# Pairfit

Should an expensive model do the whole job, or only plan it while a cheap model writes the code?

Describe your task. Pairfit works out its type, makes small tests like it, and compares one model with a pair. It works with [Devin CLI](https://docs.devin.ai/cli), [Claude Code](https://code.claude.com/docs) and [Pi](https://github.com/earendil-works/pi). One Devin or Claude plan is enough. Then it names the cheapest setup among those that passed the most.

![Sample report with simulated numbers](docs/demo.png)

The report above uses **simulated numbers**. You can make it yourself for free, with no account:

```sh
cargo run --release -- demo
```

## Use it in Docker

Agents and generated tests can run any command, so a container is the safe choice. The image includes Claude Code and Pi, not Devin.

```sh
docker build -t pairfit .

docker run --rm -it -e ANTHROPIC_API_KEY -v "$PWD:/out" pairfit \
  advise "fix bugs in my Telegram bot" --cache /out/saved.json
```

Open `pairfit-results/report.html` when it is done.

## Use it without Docker

You need Linux or macOS, Rust, Git, Python 3, and either Devin CLI or Claude Code. Pi and Node.js are optional.

```sh
cargo install --path .
pairfit doctor
pairfit advise "fix bugs in my Telegram bot" --repo ~/my-bot
```

With `--repo`, the model that writes the tests reads some of your code and recent commit titles. Everything runs with your permissions, so use a VM for code you do not trust.

New runs stop after about $10 at API prices. Change this with `--max-usd`.

### With a Devin plan

If Devin CLI is installed, Pairfit compares Opus, SWE, and Opus planning for SWE:

```sh
devin auth login
pairfit advise "fix bugs in my Telegram bot" --price swe=0
```

`--price swe=0` says that SWE is free on your plan. Check this in the model picker. If Devin reports no cost for another model, give its prices per million tokens: `--price opus=INPUT/CACHE_READ/CACHE_WRITE/OUTPUT`.

## Find the best setup for all your work

Put your past requests to AI in a text file, one per line:

```sh
pairfit map requests.txt
```

Pairfit sorts them by type, tests each type, and writes the answer to `pairfit-results/map.html`, and as a table to `map.md`: type of task, best setup, passes and cost. The money limit covers the whole list.

Public benchmark tasks can end up in training data, so models may remember the answers. Pairfit asks for new tasks based on your requests instead. This lowers the risk, but does not remove it.

## Choose setups

`A>B` means A plans and B does the work. The first setup is the baseline:

```sh
pairfit advise "add an endpoint to my API" \
  --setup "claude:opus" \
  --setup "claude:opus>claude:sonnet" \
  --setup "claude:opus>pi:openai/gpt-6.2-sol"
```

## How it works

1. A cheap model finds the type and language of your task.
2. If the same setups were tested on that type in the last 30 days, you get the saved advice.
3. Otherwise a strong model writes three small tasks with hidden checks.
4. Each check must fail on the starting files and pass twice with the reference solution. Tasks that do not are thrown away.
5. Every setup does every task in a new folder. The planner can only read files.
6. You get the cheapest setup with the most passes, and how many similar tasks it takes to pay for the benchmark.

Sign-in and network errors do not count as failed tasks. Hitting the time or money limit does.

## Limits

- Three small tasks give a hint, not a ranking. Use `--runs 3` for a better one.
- By default Claude Opus writes the tasks, which could favor Claude models. Change this with `--writer`.
- Devin support is new. It is tested with a fake agent, not yet with a signed-in account.
- Tasks are in Python or JavaScript only.
- For a single task, the benchmark costs more than it saves. It is for work you repeat.

## Similar tools

- [duobench](https://github.com/alejandro-ao/duobench) compares planner and worker models on a GitHub issue. Other models score the result.
- [repo2bench](https://github.com/amirmordechai/repo2bench) and [SelfBench](https://github.com/mupt-ai/self-bench/) build benchmarks from your pull requests.

Pairfit starts from one sentence, needs no pull requests, and remembers the answer for each type of task.

## Development

```sh
cargo test
cargo clippy --all-targets
```

The tests use a fake agent, so they cost nothing. Built with help from Devin.

The reports use the Sofia Sans font family under the [SIL Open Font License](assets/OFL.txt).
