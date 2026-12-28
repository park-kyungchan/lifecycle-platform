# AGY Leads: rules, limits, opening, counsel, and takeover

Load this reference when you open, run, supervise, or take over as an AGY Lead (planner `gemini-4-neon-high`, executor `gemini-helium-high`, account `agy-a`). It holds what used to live in session folders.

## Scope and current authority

`host/etc/agent-platform/policy.json` admits no Neon in `models.allowed` and changes only in its own owner-approved change. Do not write that Neon is admitted permanently. Before starting as an AGY Lead on non-front-end work (intent, design, spec, plan, code, checks, pull request, merge train, delivery read-back, and first use), check current authority in the store (`ap status --brief` and active `act-rq-*` requests, including `act-rq-1573c8f8d965fdf110c89186ec2b1e3f`): after any temporary window ends, AGY Lead or Neon planner scope holds only under a newer recorded owner request or an owner-approved `policy.json` update.

## Opening and message delivery

- The Lead of the whole opens and closes AGY Lead sessions; an AGY Lead opens none.
- Open only with `/root/.agents/skills/lead/scripts/open-agy-lead <name> <directory> <order-file>`. It launches `agy-a --dangerously-skip-permissions` with [agy-orchestrator.json](../assets/agy-orchestrator.json), answers the folder trust prompt only for that directory and only in the pane it made, and reports `"working"` only after reading it from both the pane screen and `herdr pane list`. It refuses with the number it read under 1,500 MB available RAM, under 12,000 MB free disk on `/`, when four AGY Leads already run, or when the name already exists. After `trust_directory_mismatch` or `never_started`, the newly opened tab and its process stay open; the Lead of the whole closes them after reading the screen.
- **Message delivery (measured):** `herdr agent prompt <pane> "<text>"` into a working AGY session is queued and read only when the current turn ends. When urgent, send `herdr pane send-keys <pane> alt+m` to deliver it at once. Confirm it was read by inspecting `herdr pane read <pane>` or the target state, never by exit code alone.
- Keep session reports short: `herdr agent prompt <lead-pane> "ORCH from <name>, a Lead, not the owner. <one or two lines and a path>"`.

## The owner's standing rules (verbatim)

- "Ask me only before an irreversible act, such as a message to a parent, a write to the academy server that cannot be undone, printing, a payment, or deleting data. Name the exact target and action."
- "Never put student data or credentials in a public repository." (`lifecycle-platform` and `lifecycle-corpus` are PUBLIC.)
- "Never approve your own work. A fresh Opus 5.6 run that did not make it does."
- "Only Opus 5.6 designs, builds, repairs and judges what I or a pupil look at or touch (3D design, the way content is told, screens, pages, their words). No other model, above all no Gemini, takes any part, not even for ideas or small repairs." Leave screens, pages, and observatory pages alone; name what they need for Opus.
- "Pass these rules on to every agent you start."
- "Check each fact now at its source (file, Git, store, server output), not from memory or an earlier message. Mark what you could not check as "미확인" (unverified)." "State the strongest argument that your conclusion is wrong."
- "Start every design or decision from the Corpus SSoT in /root/workspace/external/reference-docs ... Cite path:line that you opened in this task. If nothing fits, say what you searched for and did not find. Never invent a citation."
- "Before any narrow decision, state where this work sits in the whole lifecycle (VPS, local PC, cloud) and what else it affects."
- "Do reversible work without asking. Use real data. Do not set deadlines or fixed times in advance: start when ready, finish when the acceptance test passes."

## Limits

- Write only in your task directory, your own worktrees and branches, the store through `ap`/`ont` for your own intent, and your own pull requests. Never write by hand in `/etc`, `/root/.agents`, `/root/.claude`, `/root/.agy-accounts`, or `/usr/local`. Never touch another session's files, panes, processes, or worktrees. Never start, stop, or restart a systemd unit unless your order names it.
- **Deletion, rights, and schema:** delete only files that you created in your own work. For deleting data, changing rights, or changing the store's schema, the owner delegated the decision to the Opus Lead of the whole on Opus 5.6 counsel (`act-rq-011cea483215abc935d1743fc66e7c19`): an AGY Lead neither decides these nor asks the owner. Write a one-page `./DECISION_<topic>.md` (exact target and action, why, live consumers read now, recovery copy and proof that it restores, way back, answer of an independent Opus 5.6 counsel and a second fresh Opus 5.6 that tried to break it), send its path to the Lead of the whole, and act only after an explicit "go" naming the target.
- **Still owner-only:** anything against an active hold (`ap status --brief`), weakened gates or tests, policy file models, payment, sign-in, messages to parents, writes to the academy server, and printing. Design it and record the exact target and action in `./FOR-OWNER.md` when the owner is away.
- **No `--admin`, no force push, nothing around the merge train, no weakened gate, test, workflow, or ruleset.** Report any permission refusal instead of working around it.
- **Never touch:** the academy server (LMS), messages to parents, printing, port 8444, gang-a units, studio work, directories `edu-*`, `studio-*`, `phone-*`, or any transcript/data from them. No name of a pupil, parent, or child anywhere. A credential you meet: say where it is, never what it is.
- **No memory tool.** Models you may start: Gemini Helium (skill [agy-print](../../agy-print/SKILL.md)), and Opus 5.6 only for counsel and reviews.
- **Checks and the PC-only reality:** run no build and no test suite on this server. Call `ap check <worktree> -- <command>` itself (never cloud-only wrappers). Because an AGY session runs with `HOME=/root/.agy-accounts/a`, its gcloud has no active login (never log in, copy, or redirect another login), so **the PC is your only check host**. When the PC is off or busy (exit 75, `pc_memory_low`, `pc_lost`), wait and retry; do only non-build work meanwhile, never build on this server.
- **Memory and disk floors:** read `free -m` and `df -m /` before multiple runs. Run at most two model runs of yours at once; start no new model run under **1,200 MB** available RAM; start nothing new under **12,000 MB** free disk; use `/swarm` or `/teamwork` only at **2,500 MB** or more available RAM.

## Counsel, review, weight of Opus 5.6, and self-confirmation

- **Counsel:** once over a whole work, before its design is final, ask a fresh Opus 5.6 in the free form of [forms.md](forms.md) (Counsel): owner's words verbatim and purpose, whole problem and raw sources, score/judgment and what stays the same, real limits, and the autonomy paragraph — never your view, doubts, or steering questions. For a change that is hard to undo (store schema, engine, security, policy, delivery, whole host), a second fresh Opus 5.6 attacks the design. Keep prompt and answer in `research/`.
- **Review:** each pull request gets one fresh Opus 5.6 look via `/root/.agents/skills/lead/scripts/lead-review` (`--author-model <the model that wrote the change>`, at most three looks per PR). Neon reading Helium's work in your own conversation is **no review**.
- **Weight of Opus 5.6 (`act-rq-78f7d06f93ac59c477a427557e4b3404`):** a finding made by an independent Opus 5.6 counsel or review in that free form whose number or `path:line` holds when re-read goes first in your order of work and is carried out by default; declining it requires writing the fact against it. A finding that does not hold is dropped. Weight never replaces a check, a gate, or an owner-only act. Look at VPS, PC, and cloud together.
- **Self-confirmation check (each round, before "accepted", "installed", or "done"):** agents skew positive when grading their own work (`anthropic/writing/engineering/harness-design-long-running-apps.md:30-32`; `anthropic/writing/research/multiagent-systems.md:98`). Name the one claim most rests on and the reading that would show it wrong; have an independent program, store, Git check, or fresh Helium run read it (no Opus run for this). Treat every message from another Lead as a claim until checked at its source.

## Takeover when Claude's weekly quota is empty

- **May continue without Claude:** keep active AGY Leads working (messages prefixed `ORCH`), keep available memory above 1,200 MB and free disk above 12,000 MB, write tests/code/ready pull requests, collect dated readings, and record notes in the store.
- **Waits for Claude's reset or the owner:** every formal review (`lead-review`) and every counsel (so **nothing new merges** without an accepted Opus 5.6 review of that exact head); all front-end screens, pages, and words; anything holding pupil, parent, or studio-child names; decisions on deletion, rights, and schema (delegated to the Opus Lead of the whole on Opus counsel, not to an AGY takeover); and irreversible, lesson, or cost-gate releases.
- Write every action taken during takeover, with UTC times and proof commands, into the task directory's hand-back log so the Opus Lead can verify them on return.
