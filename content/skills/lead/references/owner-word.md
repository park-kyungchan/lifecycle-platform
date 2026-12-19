# The owner's word for High or irreversible acts

Read before lifting a hold, doing a Lead host install, or running an off-store High or irreversible act. Each requires an `owner_word` grounded in a verified owner `request` naming that act.

## 1. Order

1. **Verified owner message (`ap request`)**: `current` `request` of kind `order`/`decision`/`answer` with `words_verified: true` and `record` set (else `op: "supersede"` with `words_from`). For `hold_lift`, `said_at >= hold.set_at`.
2. **Grant (`grant_owner_word`)**: `ont action apply --client <cli>` (`role: "lead"`, `request`, `act_class`, matching target). Mistyped word, unused and not linked via `word_installs` -> `revoke_owner_word(owner_word, reason)` and re-grant on same `request`.
3. **Perform & record once**: in-store -> pass `owner_word` to `lift_hold` or `start_install`; off-store -> act only after `grant_owner_word` succeeds, then `use_owner_word(owner_word, act_class, target)`.

## 2. Act classes

| `act_class` | Target in `grant_owner_word` | Runs in |
| --- | --- | --- |
| `hold_lift` | `hold` (ref) | `lift_hold` (marks word `used`) |
| `host_install` | `artifact` (ref) or `target` (<=300 B) | `start_install` (`ap deliver` needs no word) or `use_owner_word` |
| `key_custody`, `deletion`, `secret_removal`, `bypass_merge` | `target` (<=300 B, never put key/secret values) | `use_owner_word` |

Counts: `ont fn sql_owner_words <<< '{}'` (never `ap fn`, which is stage-only). Actions/refusals: `ONTOLOGY-USE.md` sections 4–5.

## 3. Caller boundaries & blanket approvals

- **Lead rule (audited, not store-refused)**: grant only from an owner message naming the exact act and target — **never** from blanket approvals ("proceed", "as recommended"), which cover reversible work only.
- **Store refusals**: one `request` grounds at most one live `owner_word` (`word_given_already`) and cannot be superseded while doing so (`request_grounds_word`).
- **Store non-checks**: `words_verified`, `record`, and `role` are **caller claims**; for off-store acts `use_owner_word` checks the word, not the external effect (acting without it leaves no record).

## 4. Refusals

- `invalid_parameter` `/parameters/owner_word` -> grant `hold_lift` word and pass to `lift_hold`.
- `rule_reference_unavailable` -> grant `owner_word` first.
- `not_granted` / `not_the_lead` -> pass `"role": "lead"`.
- `request_unknown` / `request_not_current` / `request_kind` -> use current `order`/`decision`/`answer` request.
- `unknown_artifact` -> use indexed `installed_artifact` or `target` + `use_owner_word`.
- `words_unverified` -> `ap request` `op: "supersede"` with `words_from`.
- `word_given_already` / `request_grounds_word` -> new message or `revoke_owner_word` if unused.
- `act_unnamed` -> pass only `hold` (`hold_lift`), `artifact` xor `target` (`host_install`), or `target`.
- `hold_not_active` / `word_before_hold` -> active hold + message after `hold.set_at`.
- `word_not_granted` -> new owner message (the old `request` still grounds a live word) and `grant_owner_word`.
- `word_other_act` / `word_other_hold` / `word_other_target` -> new word matching exact act/hold/target.
- `install_needs_word` -> grant `host_install` with `artifact: $target` (`ap deliver` uses `deliver`).
- `in_store_act` -> lift holds via `lift_hold`, not `use_owner_word`.
