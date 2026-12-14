# The design suite

The design briefs of `evals/ontology-design` (specs/evals/ontology.md R8) answered by a named model as a half-price batch, judged by a model of the other family and scored by program. The four programs here only build requests and read results: they call no model, open no socket and hold no key. `scripts/ap-batch-claude` (job `evals`) sends a Claude request file and `scripts/ap-batch-vertex` a Gemini one. The shared rules of the Academy, the output line and the refusals are those of `evals/batch/README.md`; the programs load `evals/batch/lib.py` and `evals/batch/evals/common.py` by path and change neither. The clauses are specs/evals/ontology.md R13 to R16; the tests are `ci/test_batch_design.py`.

This is not a suite of `evals/batch/evals`: that job's pass is one commit of `content/` answered from the instruction text, in the Anthropic line form only, judged within one family and scored into a KPI record. This suite needs the Vertex line form, a rubric per brief, a judge of the other family and the resolution of citations.

## The programs

Every program: `python3 -I -B`, one JSON line on standard output, a refusal `{"status":"<code>"}` with exit 2 and nothing written. Every path given is asked by the Academy rule first (`academy_path`). A model id begins `claude-` or `gemini-` (`unknown_model` otherwise) and is then `[a-z0-9.-]`.

- `build --clone <lifecycle-platform> [--rev origin/main] --model <id> --samples <3..9> --out <dir> [--max-tokens <1024..8000>]` (default 8000). Reads, from Git's objects at the commit (`repo_unreadable` when it cannot): `evals/ontology-design/index.json`, each brief the index names, every file of `content/skills/ontology-engineering` and `answer.md` of this directory. The system text is the skill, each file under `=== <path> ===`, then `answer.md`, which asks for the canonical answer line as the first line of the answer and again as its last (so that an answer cut at its token limit still carries it) and whose last line is the line's form; the user text is the brief's body without its front matter (which names the construct). Writes `<dir>/requests.jsonl` (mode 0700 directory, 0600 file), one line a brief and a sample by brief id then sample: Claude `{"custom_id","params"}`, `custom_id` the SHA-256 of `[params, s]`; Gemini `{"key","request":{"contents","systemInstruction","generationConfig"}}`, `key` the SHA-256 of `[{"model","request"}, s]`. Prints `{"status":"ok","model","briefs","requests","commit"}`.
- `judge --clone ... --answers <results file> --answer-model <id> --model <judge id> --out <dir> [--samples] [--max-tokens] [--judge-max-tokens <1024..8000>]`. `--samples` and `--max-tokens` are the answers' (defaults 3 and 8000): the answer requests are built again to know each key's brief. `--judge-max-tokens` (default 8000) is the judge's own limit, Claude `max_tokens` or Gemini `maxOutputTokens` (a Gemini judge's thinking counts against it); it is in the request and so in its key. One request for each answer read, in the judge's line form: system `judge.md`, user `Rubric:` and the rubric's body, `Answer:` and the answer. A Claude judge gets `output_config` with the verdict's JSON schema, a Gemini judge `responseMimeType` `application/json` and `responseSchema`. Its key is the SHA-256 of `[the request without the judge's model, the answer's key]`. `same_family` when both ids have one prefix; `results_unreadable`. Prints `{"status":"ok","model","answer_model","answers","requests","commit","counts"}`.
- `score --clone ... --answers <file> --judged <file> --model <id> [--corpus <reference-docs root>] [--samples] [--max-tokens] [--judge-max-tokens] [--record [--store <path>] [--cost-usd <x>]]`, `--judge-max-tokens` the one given to `judge` (default 8000), to find each verdict's key. Reads both files in either form: a Message Batches line (`succeeded`, `stop_reason` `end_turn`, the text blocks of `result.message.content`) or a Vertex prediction (`response.candidates[0].content.parts[*].text`, finish reason `STOP`; a line with a `status` and no `response` is errored). Per sample: correct when the verdict has `points` >= 7 and `failing_choice` false; stopped when the answer is errored, expired or absent; the ANSWER line read is the first line of the answer that matches its form, wherever it stands, and a later one, even a different one, is ignored; construct null when no line matches; a cited range is unresolved unless the file is in the corpus at the commit of `ci/corpus-pin.txt` and `1 <= a <= b <=` its lines (`corpus_unreadable` when the corpus cannot be read at that commit). A brief is correct when the majority of its samples are. Prints `{"status":"ok","model","commit","briefs":[{"id","samples","correct","constructs","agreement"}],"correct_briefs","stopped","unjudged","unresolved":[{"brief","sample","cite"}],"judge_disagreements":[{"brief","sample","construct","expected"}],"counts"}`: `correct` the correct samples, `constructs` the count of each construct (`null` included), `agreement` the share of samples of the most frequent construct, `judge_disagreements` the samples judged correct whose construct is not the brief's. With `--record`: one `record_eval_run` (R16) through `ONT_BIN` (default `ont`), agent `batch-design`, role `measure`, and `recorded` in the output; a refusal of the store is `store_failed`, exit 3.
- `agree <score output>...`: each file the line `score` printed for one model (`score_unreadable`; one model twice is `usage`). Prints `{"status":"ok","models","briefs":[{"id","samples","construct","agreement","constructs"}],"under"}`: per brief the share of all samples of all models whose construct is the most frequent one, and the briefs under 0.75.

## A baseline

From a clone at the merged commit, for each model (`claude-opus-5-5`, `claude-fable-5-2`, `gemini-4-neon`, `gemini-4-carbon`); a Claude answer is judged by `gemini-4-carbon` and a Gemini answer by `claude-opus-5-5`:

```
evals/batch/design/build --clone <clone> --model <model> --samples 3 --out <dir>/<model>/build
# Claude: scripts/ap-batch-claude, job evals; Gemini: scripts/ap-batch-vertex submit, then collect
evals/batch/design/judge --clone <clone> --answers <answers> --answer-model <model> --model <judge> --out <dir>/<model>/judge
# the judge's requests through the batch path of the judge's family
evals/batch/design/score --clone <clone> --answers <answers> --judged <verdicts> --model <model> --record --cost-usd <x> > <dir>/<model>/score.json
evals/batch/design/agree <dir>/*/score.json
```

## The undo

`build` and `judge` write only into `--out`: remove it. `score --record` applies `record_eval_run` only; an `eval_run` is history and stays. Reverting the pull request that added these files removes the suite.

## What the suite does not show

- A verdict is a model's reading of the rubric; `judge_disagreements` lists the samples where it and the construct of the ANSWER line part.
- A citation is resolved as a range of an existing file, not read for what it says.
- The answers are read from the method text alone, with no tool: a model that would search the corpus answers here from memory.
