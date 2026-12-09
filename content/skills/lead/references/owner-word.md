# The owner's word for High or irreversible acts

Read before lifting a hold, doing a Lead host install, or running an off-store High or irreversible act. Each such act needs an `owner_word` grounded in a verified owner `request` that names that act.

## 1. The order

1. **Verified owner message (`ap request`)**: Ensure the owner's message is a `current` `request` of `kind` `order`, `decision`, or `answer` with `words_verified` true and `record` set. If recorded unverified (e.g. first prompt), run `ap request` (`op: "supersede"`) with `words_from` (`record`, `at`) first. For `hold_lift`, `said_at` must be at or after `hold.set_at`.
2. **Grant one word (`grant_owner_word`)**: Apply via `ont action apply --client <cli>` with `"role": "lead"`, `request`, `act_class`, and the one target field matching `act_class` (returns the `owner_word` key). If mistyped before use or install link, run `revoke_owner_word(owner_word, reason)` and re-grant on the same `request`.
3. **Perform and record once**:
   - In-store: pass `owner_word` to `lift_hold` or `start_install` (`role: "lead"`).
   - Off-store: act only after `grant_owner_word` succeeds, then run `use_owner_word(owner_word, act_class, target)` (`role: "lead"`).

## 2. Act classes and where each runs

| `act_class` | Target in `grant_owner_word` | Runs in | Notes |
| --- | --- | --- | --- |
| `hold_lift` | `hold` (ref `hold`) | `lift_hold` | Sets `hold.lift_word`, `lifted_at`, word `used`. |
| `host_install` | `artifact` (ref `installed_artifact`) | `start_install` | Lead hand install; `ap deliver` (`role: "deliver"`) needs no word. |
| `host_install` | `target` (string, <= 300 B) | `use_owner_word` | Unindexed host file (e.g. policy file) installed by hand. |
| `key_custody` | `target` (string, <= 300 B) | `use_owner_word` | Name key/host in words; never put key material in `target`. |
| `deletion` | `target` (string, <= 300 B) | `use_owner_word` | Name deleted path/resource in words. |
| `secret_removal` | `target` (string, <= 300 B) | `use_owner_word` | Name secret/repo in words; never put secret values in `target`. |
| `bypass_merge` | `target` (string, <= 300 B) | `use_owner_word` | Name pull request/branch in words. |

Read counts via `ONT_ROLE=lead ont fn sql_owner_words` (never `ap fn`, which is stage-only). See `ONTOLOGY-USE.md` sections 4 and 5 for `ont action apply`.

## 3. Blanket approvals and store boundaries

- **Lead rule (audited, not refused by the store)**: Grant an `owner_word` only from an owner message that explicitly names the act and its target. Never grant from a blanket approval (e.g. "as recommended", "proceed"), which covers reversible work only.
- **Store refusals**: One `request` grounds at most one live (`granted` or `used`) `owner_word` (`word_given_already`), and cannot be superseded while it grounds one (`request_grounds_word`).
- **Store non-checks**: `words_verified`, `record`, and `role` are caller claims; for off-store acts `use_owner_word` checks the word, not the external effect (acting without it leaves no record).

## 4. Refusals and ways out

| Refusal | Meaning | Way out |
| --- | --- | --- |
| `invalid_parameter` `/parameters/owner_word` (engine) | `lift_hold` omitted required `owner_word`. | Verify message, `grant_owner_word` (`hold_lift`), pass `owner_word` to `lift_hold`. |
| `rule_reference_unavailable` (engine) | `use_owner_word` (or `lift_hold`/`revoke_owner_word`) passed no existing `owner_word`. | Grant a word via `grant_owner_word` first and pass its key. |
| `not_granted` (engine) / `not_the_lead` | Missing `role` or caller is not `lead`. | Apply with `"role": "lead"`. |
| `request_unknown` | `request` does not exist. | Run `ap request` (`op: "list"`) and pass a current key. |
| `unknown_artifact` | `artifact` is not in `installed_artifact`. | Pick an indexed `installed_artifact`, or grant `target` and run `use_owner_word`. |
| `words_unverified` | `request.words_verified` false or `record` absent. | Run `ap request` (`op: "supersede"`) with `words_from` first. |
| `request_not_current` | `request.status` is not `current`. | Use the current `request` or record a new owner message. |
| `request_kind` | `request.kind` not `order`, `decision`, or `answer`. | Obtain an order, decision, or answer from the owner. |
| `word_given_already` | `request` already grounds a `granted`/`used` word. | Ask for a new message naming this act (or `revoke_owner_word` if unused and wrong). |
| `act_unnamed` | Target fields do not match `act_class` uniquely. | Pass only `hold` (`hold_lift`), `artifact` xor `target` (`host_install`), or `target`. |
| `hold_not_active` | Named `hold` is not `active`. | Check `holds_on_work`; only active holds grant or lift. |
| `word_before_hold` | `request.said_at` precedes `hold.set_at`. | Ask the owner for a message after the hold was set. |
| `word_not_granted` | Word is `used`, `revoked`, or linked via `word_installs`. | Obtain a new owner message and `grant_owner_word`. |
| `word_other_act` | `owner_word.act_class` differs from action's class. | Pass a word granted for this `act_class`. |
| `word_other_hold` | `lift_hold` word names another hold (or none). | Grant a `hold_lift` word naming this exact `hold`. |
| `install_needs_word` | Non-`deliver` `start_install` lacks unused `host_install` word for `target`. | Grant `host_install` with `artifact: $target` and pass `owner_word` (`ap deliver` uses `deliver`). |
| `in_store_act` | `use_owner_word` called with `hold_lift`. | Lift holds via `lift_hold`, not `use_owner_word`. |
| `word_other_target` | `use_owner_word` `target` differs from `owner_word.target`. | Pass the exact `target` the word names, or grant a word with `target`. |
| `request_grounds_word` | `supersede_request` on request grounding a live word. | `revoke_owner_word` first if unused, or leave request and record a new message. |
