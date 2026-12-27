# Agent platform

A small Rust workspace of the command `ap`. Native Claude Code, Antigravity CLI
(`agy`) and Hermes own their sessions, tools and lifecycle.

`crates/ap` implements the 20 verbs `version`, `run`, `gate`, `review`, `unit`,
`deliver`, `request`, `intent`, `status`, `explain`, `work`, `policy`, `watch`,
`check`, `fn`, `hook`, `door`, `measure`, `evolve` and `merge` (`crates/ap/src/main.rs` `VERBS`);
[crates/ap/README.md](crates/ap/README.md) documents each. `ap gate merge` was
retired at R16 and replaced by `ap merge request`. The earlier installer's verbs
were removed; the command refuses them like any unknown verb.

`./check` is the one check of this repository and what the CI job `rust` runs:
the content check, the test of the install script,
format, lints as errors, all tests, and the rehearsal of `ontology/work.schema.json`
against the engine built from `engine/` and named by its Git tree id
([deploy/README.md](deploy/README.md), "An engine change").
`engine/` holds the source of the Ontology engine with its history, a
workspace of its own whose steps `./check engine` runs
([engine/README.md](engine/README.md)).
`host/` holds the host's configuration with its history: the policy file that
`ap deliver` installs through `host/scripts/install-etc.sh`, the recorded copies of
host files and the system Git configuration ([host/README.md](host/README.md)).
How an agent works here: [AGENTS.md](AGENTS.md). What blocks a pull request: [REVIEW.md](REVIEW.md).

Source changes require independent review and Lead integration. Real-host
installation and runtime activation require their separately authorized evidence.

Legacy TypeScript packages and administrative tooling are retired by the
user-approved 2026-11-04 repository reorganization. Their source remains in Git
at `57813009fdde43f99bb1798d031a1c88dabe5358`. The pushed recovery tag `archive/agent-platform-pre-strip-20261104` preserves
all retired source and the 14 historical custody files. No separate Drive copy
is required for these Git-tracked files by the user's explicit direction.

Public runtime references and the generic skill bundles are tracked in
[content](content/README.md). `scripts/install-content.sh` installs them on the
host, and `ap deliver` calls it; readers use `content/SHA256SUMS` when a commit
holds it, or compute the same sorted list from the commit's Git tree of
`content/`.

<!-- probe of a run without Rust; never merged -->
