# The shared instructions: `content/`

Purpose: every agent of every CLI on this host loads `content/AGENTS.md`, installed as `/root/.agents/AGENTS.md`, when it starts, and reads the skills and references of `content/` when a task needs them. This file says only what must hold for these texts for ever. What they say otherwise, and how they are divided, is free: they are written for models that judge well, in plain full sentences that give the goal, the limit and the reason. R1 to R3 and R7 fixed the headings and repeated the text; they are retired and their numbers are not used again, and so is the specification of the Lead skill, which did the same.

## Requirements

- R4: `content/AGENTS.md` is prose and lists: no line begins with `|` (`agents_table`). It has no limit of bytes or of the length of a line, because such limits pressed the text into a style that nobody could read.
- R5: Every absolute path that `content/AGENTS.md` names exists on the host or is written as a pattern, with `<name>` or `*` (`agents_path_missing`). The check runs where the host is present (`/root/.agents/AGENTS.md` exists, or the file the variable `CONTENT_CHECK_HOST` names, which the tests set) and elsewhere prints one line and skips.
- R6: Retired with the removal of the model-name, effort, version, date and volatile-value bans from `ci/check-content.py`.
- R8: No credential, no private data and no name of a student stands in `content/`, which is public. A rule about safety, about the user's authority or about review that leaves the text is named in the pull request with its old place and with one of three things: the refusal that replaces it, shown by the output of a planted violation; its new place; or the reason why it is dropped. No file names the legacy memory service, Hindsight (`retired_memory_named`), because long-term memory is off until the user deploys it anew.
- R9: No evaluation suite gates a change of the text. The change passes `ci/check-content.py` and its review, and after delivery one session of each CLI that loads the file shows the new text in its own record.
- R10: The rules that only the user may change stay.
  In `content/AGENTS.md`: credentials, the sessions of other agents and global configuration, public repositories and private data, models only by the policy file and a fresh Opus 5.6 reviewer that did not write the change (with the owner's word for that head for a change that the reviewer reports as weakening a gate file), the programming languages, Korean to the user, what only the user can accept, long-term memory off, SSH host keys and the Tailscale boundary, the verified recovery copy before a deletion, that a stop overrides, that an approval covers only the act it names, that hard-to-undo, policy and whole-host changes get a reviewed design, and that an intent, a design, a plan, a deployment and whatever else affects the whole host gets counsel once over the whole work from a fresh Opus 5.6 run before it is settled (free of it are only the carrying out of what was decided, and a fix that one revert undoes and whose right result is already written), and that Gemini gives no counsel (`agy-print` is for checking facts, not counsel).
  In the skills and references: policy and whole-host designs are reviewed, a counsel never stands in for the user, confirmations come as typed messages, every schema version is installed only after the user accepted it in a typed message, a review or design run never skips permission prompts, an approval covers only the act it names, what only the user can give, what always blocks a change, that a headless prompt is not recorded as words of the user, that no secret or student name enters a prompt, that a report shows no credential and no private data, and that a creative studio tool is used only when the user names it.
  `ci/check-content.py` looks for a few words of each in one line of its file (`owner_rule_missing`, the table `OWNER_RULES`); the sentence around them is free.
- R11: What the text quotes exists. In backticks and in fences, a verb of `ap`, the word after it and its long flags stand in the help text of the crate (`unknown_ap_command`, `unknown_ap_flag`); a function, a view and an action that a call of `ont` names stand in `ontology/work.schema.json` (`unknown_ontology_name`), and the call gives every required parameter and no unknown one (`quoted_call_parameters`, `quoted_call_malformed`); any other name with an underscore is a name of the schema or a literal of the source (`unknown_ontology_name`). A file, a section and a route that the text names exist (`route_to_missing_file`, `route_to_missing_reference`, `route_to_missing_section`, `broken_relative_link`, `unknown_readme_section`).
- R12: One list, the section "Rules a strong model may skip" of `content/skills/lead/references/orders.md`, names the rules that a strong model may skip.
  Each row quotes the rule in words that stand in the file it links, and gives what the model does instead and the reason.
  The section says which models are strong, that every other model keeps every rule, and what nobody skips.
  No row names a hold, a stop, a credential, private data, the front end, a counsel, a review, a deletion, the owner's word or a line that R10 guards.

## Interface

`ci/check-content.py` holds R4, R5, R10, R11, skill frontmatter (`skill_without_frontmatter`), and the last sentence of R8, each with a test in `ci/test_check_content.py` that plants the fault. The rest of R8 and R9 are held by the reviewer of the change.
R12 is held by the class `SkippableRules` of `ci/test_check_content.py`, which reads the list itself and plants its faults.

## Not included

- No check that a rule is followed: a rule that can be checked at the act belongs there and not in the text.
- No check that a quoted command does what the sentence says: the reviewer reads it.
