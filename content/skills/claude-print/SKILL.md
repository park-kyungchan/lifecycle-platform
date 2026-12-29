---
name: claude-print
description: "One headless Claude Code run (\"claude -p\", \"claude로 리뷰\"): a fresh Opus 5.6 review of any other run's work, a counsel or a proposal with a fresh context, an attack on a design, or a lookup."
---

# claude-print

One prompt, one run, one file as the answer. The run cannot ask back. [forms.md](../lead/references/forms.md) says when a one-off run is the right way, and what a counsel, a proposal, an attack and a review need in their prompt.

## Write the prompt

The source is `anthropic/writing/blog/getting-the-most-out-of-opus-5-6.md`, below `/root/workspace/external/reference-docs/`; the numbers are its lines. The run reads that guide itself. Give it:

- **The whole problem, not the steps** (`:63-115`): the goal, how the answer is judged or scored, the time it has, what must stay the same, and that nobody will answer questions.
- **The sources themselves** (`:167-212`), by path, drawings and screenshots included, instead of your description. With more than one source, ask what in them does not match: it shows whether the run read them.
- **How much to check** (`:386-403`): a writing run tests what it changed once and runs the full suite once at the end, without benchmarks or repeats. For a migration or a fault that is hard to reproduce, say that it may check as much as it needs. Other work it notices, it lists and leaves alone.
- **A first pass or finished work** (`:323-384`). A second round is a new run with the first result and single, clear points; "improve it" is none.
- **What others found, as claims to test** (`:417-425`), not to obey.

Do not tell a run that judges which answer you expect. Put no credential, token, cookie or student name into a prompt.

## Choose the model and the account

`scripts/claude-pick --task <review|lookup|check|design|author>` prints one JSON line with the model, the effort and the account home, and refuses what the policy or the quota does not admit; `--model`, `--effort`, `--floor` and `--account` override it. `exhausted` (exit 3) means that no account has room: say so and wait. It leaves out the API-key account, which is on hold (`act-rq-5803d722`); do not name it by hand.

Medium is the start, `low` is for what you check quickly yourself, and `high` is for a design, a counsel or a guarded review. A level does not mean the same on the next model (`:433`): compare again before you rely on it. Every review is a fresh Opus 5.6 run of any other run's work, never an author ranked above it in `reviews.rank`; a counsel is no review.

## A run that only reads

Start `ap-adhoc-run --runtime claude` in the background from a scratch directory, with `--trace-id`, `--prompt-file`, `--out`, `--session`, and one of `--task review`, `--task lookup` or, for a counsel, `--task design --role counsel`. Name with `--read-dir <dir>` every directory that the prompt names; without it the run sees an empty one. It allows reading tools only, starts no MCP server, keeps a record with tokens and cost, counts the run to its series, and adds the guide; a bare `claude -p` does none of that. It also asks a lookup and a counsel for small tool outputs; `--full-read` turns that off when a source has to be read in full.

- It stops after 300 seconds, a counsel after 1800; `--timeout` changes it.
- The output file is written only when the run succeeds; until then an older answer may still lie there. Read `exit_code` and `failure_reason` in the record that the call prints. A `failure_reason` that begins with `claude_stop_` is an answer cut short or declined, and `model_downgraded` means that a weaker model answered: neither is an answer.
- A request about security, cryptography, biology or the training of language models can be refused or answered by an older model (`anthropic/writing/news/claude-opus-5-6-and-sonnet-5-6.md:399-441`). When a review or an attack is refused, say so, let Helium check the facts, and go on only with what can be undone.
- It writes the prompt cache for five minutes; `FORCE_PROMPT_CACHING_5M=0` is for a run in which one command lasts longer.
- The 21st run of a series (`series_limit`) and the third completed review of one act (`look_limit`) are refused; `--lead-decision <key>` opens both.

## A run that writes

`ap-adhoc-run` cannot write to a worktree, so a bounded piece of writing is the one start by hand. It works in the task's own worktree, and its prompt names the files it may change; no other run writes to a repository or the store. `AP_REQUEST_SKIP=1` is not optional: without it the hook records the prompt in the store as words of the user. Without `--strict-mcp-config` the run gets every connector of the account, mail and chat among them.

```bash
AP_REQUEST_SKIP=1 CLAUDE_CONFIG_DIR=<home> timeout <seconds> claude -p --model <model> --effort <effort> --strict-mcp-config --permission-mode acceptEdits --allowedTools "Read,Edit,Write,Bash" --output-format json < prompt.md > run.json 2> run.err
python3 -I -c 'import json; r = json.load(open("run.json")); print(r["is_error"], r["stop_reason"], *r["modelUsage"]); r["is_error"] or r["stop_reason"] != "end_turn" or open("report.md", "w").write(r["result"])'
```

Home, model and effort are what `claude-pick` prints. The second line writes the report only when the run ended normally, and prints the models that answered; when an older Opus is among them, a safeguard passed the work on (`:458-460`): say so in your report.
