---
name: claude-print
description: "One headless Claude Code run (\"claude -p\", \"claude로 리뷰\"): a fresh Opus 5.6 review of any other run's work, a counsel or a proposal with a fresh context, an attack on a design, or a lookup."
---

# claude-print

One prompt, one Claude Code run that is not interactive, usually one file as the answer. [forms.md](../lead/references/forms.md) says when a one-off run is the right way, and what a counsel, a proposal, an attack and a review need in their prompt. This page holds how to write the prompt and how to run it.

## Write the prompt

The source is `anthropic/writing/blog/getting-the-most-out-of-opus-5-6.md`, below `/root/workspace/external/reference-docs/`; the numbers are its lines. Open the passage when a point decides your case.

- **The whole problem, not the steps** (`:63-115`): the goal, how the answer will be judged or scored, the time it has, what must stay the same, and that nobody will answer questions. Leave the way open.
- **The sources themselves** (`:167-212`): name the path of a drawing, a photo or a screenshot instead of describing it; the run opens images with Read. With more than one source, ask also what in them does not match (`:196`): it shows whether the run read them.
- **How much to check** (`:386-403`): Opus 5.6 checks more than it needs to unless told. A writing run tests what it changed once and runs the full suite once at the end, without benchmarks or repeats; for a migration or a fault that is hard to reproduce, say that it may check as much as it needs. Other work it notices, it lists and leaves alone.
- **First pass or finished** (`:323-384`): say which one you want. The run cannot be asked back, so a second round is a new run with the first result and single, clear points ("improve it" is none). For a page or a chart, set a limit such as two rounds (`:384`).
- **What others said is a claim** (`:417-425`): when you pass on a finding or an objection of another agent, ask the run to test it, not to obey it.
- **Small tool outputs** (`:473-481`): `ap-adhoc-run` gives a lookup and a counsel the guide's text itself, so leave it out of the prompt. `--full-read` turns it off when a source has to be read in full; a review or an author prompt never holds it.

## Choose the model and the account

`scripts/claude-pick --task <review|lookup|check|design|author>` prints one JSON line with the model, the effort and the account home. The task sets the model and the effort; the policy file and the quota that is left admit them or refuse. `--model`, `--effort`, `--floor` and `--account` override it. It refuses what the policy does not admit, and stops with `exhausted` (exit 3) when no account has room; say so and wait. Every review is a fresh Opus 5.6 run of any other run's work, never an author ranked above it in `reviews.rank`; a counsel is no review, so a Claude session may take the counsel of a fresh Claude run. `claude-pick` leaves out the API-key account, which is on hold (`act-rq-5803d722`); do not name it by hand.

The names `opus` and `sonnet` move to the newest model by themselves, and a level of effort does not mean the same on the next one (`anthropic/writing/blog/getting-the-most-out-of-opus-5-6.md:433`): compare again before you rely on a level. Medium is the start and `low` is for what you check quickly yourself; by the rule of this host, `high` is for a design, a counsel or a review that the skill `lead` puts there. A request about security, cryptography, biology or the training of language models can be answered by an older model or refused (`anthropic/writing/news/claude-opus-5-6-and-sonnet-5-6.md:399-441`); when a review or an attack on a design is refused, say so, let Helium check the facts, and go on only with what can be undone.

## Run it

Run `ap-adhoc-run --runtime claude` in the background from a scratch directory for every run that only reads: a review (`--task review`), a counsel (`--task design --role counsel`), or a lookup (`--task lookup`), with `--trace-id`, `--prompt-file`, `--out`, `--session`, and `--read-dir <dir>` for each directory that the prompt names. A Claude design run without `--read-dir` sees an empty directory. It sets the switches itself (reading tools only, no MCP servers, the prompt kept out of the store's words of the user), defaults `FORCE_PROMPT_CACHING_5M=1` (override with `FORCE_PROMPT_CACHING_5M=0` if a turn or command may pause longer than five minutes), keeps a record with tokens and cost, and counts the run to its series; a bare `claude -p` does none of that. When the guide file exists, it also appends the Opus 5.6 guide instruction (before the small-tool-output text, and kept under `--full-read`) and adds the guide's directory once for every `opus`-tier run, reviews included. It stops the run after `--timeout` seconds (1800 by default for `--task design --role counsel`, 300 otherwise). The output file is written only when the run succeeds: until then, and after a failure, it is missing or still holds an older answer, so read `exit_code` and `failure_reason` in the record that the call prints (a call refused before it starts prints only a `code` on standard error). A `failure_reason` that begins with `claude_stop_` is an answer cut short or declined (`:466-471`), and `model_downgraded` means a weaker model of that tier answered (`:458-460`); both exit `1`, leave `--out` unwritten, and keep the text in the log. `served_models` names the models that answered, and when a successful run names none, `model_downgraded` is `null` and stderr says the served model is unknown without failing the run. Put no credential, token, cookie or student name into the prompt.

The 21st run of a series (`series_limit`) and the third completed review of one act (`look_limit`) are refused, where an act is the trace id without its trailing commit and a series also drops the round and part. `--lead-decision <key>` opens both.

A bounded piece of writing works in the task's own worktree, with `--permission-mode acceptEdits`, `--allowedTools "Read,Edit,Write,Bash"`, `--strict-mcp-config` (without it the run gets every connector of the account, mail and chat among them), a `timeout`, and a prompt that names the files it may change. Any other run writes nothing to a repository or the store. Because `ap-adhoc-run` cannot write to a worktree, this is the one start by hand, where `AP_REQUEST_SKIP=1` is not optional, since without it the hook records the prompt in the store as words of the user.

```bash
AP_REQUEST_SKIP=1 CLAUDE_CONFIG_DIR=<home> timeout <seconds> claude -p --model <model> --effort <effort> --strict-mcp-config --permission-mode acceptEdits --allowedTools "Read,Edit,Write,Bash" --output-format json < prompt.md > run.json 2> run.err
python3 -I -c 'import json; r = json.load(open("run.json")); print(r["is_error"], r["stop_reason"], *r["modelUsage"]); r["is_error"] or r["stop_reason"] != "end_turn" or open("report.md", "w").write(r["result"])'
```

The second line writes the report only when `is_error` is false and `stop_reason` says "end_turn"; anything else can be an answer cut short (`:471`), and an older report then stays. It prints both and the models that answered; an older Opus among them means that a safeguard passed the work on (`:458-460`): say so in your report. Home, model and effort are what `claude-pick` prints; `FORCE_PROMPT_CACHING_5M=1` writes the prompt cache for five minutes instead of one hour, so leave it out when a single command runs longer than five minutes.
