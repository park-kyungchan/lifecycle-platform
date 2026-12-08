# Store

Purpose: The store file and its opening rules.

Moved from crates/ont/README.md (opening text); crates/ont-store/README.md (whole file) at cf328f3c07623d39f300cb3a84599bed30ca258a; requirement ids, "Not included" and "Open" are added when a section's contract changes.


- R1: The `ont` command: `schema check|install`, `describe`, `get`, `backup`, `index`, `search`, `around`, `aggregate`, `log`, `action list|validate|apply` over a format 4 store (format 3 upgrades only on a writable open; a read refuses with `store_upgrade_required`).

- R2: `describe` lists readable views with their `name`, `args` and `object_type`, including through `ont_describe`.
- R3: Empty or whitespace-only stdin defaults to `{}` for `describe` and `action list`; commands with required fields report the first missing field.
- R4: Reference search filters require a full Id, obtainable by searching the referenced type.
- R5: Refusals may include a top-level `hint`; submission hints use fixed recovery text selected by failed criterion codes (unknown codes get a generic repair), without request values.
- R6: Store creation and existing-store opens refuse symbolic links at the store file, its containing directory, or that directory's parent (exactly two directory levels; aliases above them are allowed), SQLite sidecars (`-journal`, `-wal`, `-shm`), `edits.jsonl` or its lock with `store_path_is_symlink` and field `--store`.
- R7: SQLite opens use `SQLITE_OPEN_NOFOLLOW` against a swapped final database path; the parent path is canonicalized after the guard so host aliases above the two checked directory levels can open normally.
- R8: Parent and adjacent file checks are pre-open checks: concurrent replacement after inspection remains outside this guarantee; edit-log descriptors separately use `O_NOFOLLOW`.
- R9: Default-store aliases retain `install_requires_commit`.
- R10: Git provenance strips userinfo only when its host boundary is certain.
- R11: Raw-slash credentials and ambiguous port/path-`@` forms use the checkout path as provenance instead; `strip_credentials` returns `None` for ambiguity.
- R12: Scp-like userinfo requires exactly one `@` and no `/` before the first `:`; a `:` before the first `@` falls back rather than assuming a password boundary.
- R13: Ordinary ports and local paths remain intact.


Consumers: the `ont` command and domain crates that pin this repository.
- R29: Opening an existing store never creates or initialises a missing store (`store_not_found`).
- R71: `ont backup` follows the normal rotation (newest three kept).

(Legacy single-file `ont-store` crate requirements R14–R28, R30–R56 were retired with `ont-store`; see `store-sql.md` for `ont-sql`.)

## Who can reach a store

- R72: The store file that `ont schema install` creates (schema-language.md R22) and the files the two appends create, `edits.jsonl` (action.md R18) and `refusals.jsonl` (action.md R95), have mode 0600; a store file a consumer creates another way has the mode its creator gave it. A process of an account that is neither their owner nor root cannot open a file of mode 0600, whatever program it runs: the operating system is the boundary against such a process (a stage that runs under an account of its own is one), and the engine's own refusal `principal_not_trusted` is not that boundary.
- R73: Among callers of one OS account the role is a claim and the grant a guard against error, not a boundary: a caller may claim any role the roles file (action.md R113) admits its principal to, and its account can open the store file without `ont`.

The boundary between hosts is the peer identity that `ont serve` will take from the tailnet; nothing of it exists here.
