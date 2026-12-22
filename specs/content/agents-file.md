# The shared instructions: `content/`

Purpose: every agent of every CLI on this host loads `content/AGENTS.md`, installed as `/root/.agents/AGENTS.md`, when it starts, and reads the skills and references of `content/` when a task needs them. This file says only what must hold for these texts for ever. What they say otherwise, and how they are divided, is free: they are written for models that judge well, in plain full sentences that give the goal, the limit and the reason. R1 to R3 and R7 fixed the headings and repeated the text; they are retired and their numbers are not used again, and so is the specification of the Lead skill, which did the same.

## Requirements

- R4: `content/AGENTS.md` is prose and lists: no line begins with `|` (`agents_table`). It has no limit of bytes or of the length of a line, because such limits pressed the text into a style that nobody could read; the check reports the size of every file (`specs/content/volatile-facts.md` R7).
- R5: Every absolute path that `content/AGENTS.md` names exists on the host or is written as a pattern, with `<name>` or `*` (`agents_path_missing`). The check runs where the host is present (`/root/.agents/AGENTS.md` exists, or the file the variable `CONTENT_CHECK_HOST` names, which the tests set) and elsewhere prints one line and skips.
- R6: No file of `content/` names a model (`model_name_in_content`): the policy file and the pickers do. `content/AGENTS.md` and the frontmatter of a skill hold no date, version, token window, effort, session or pane id or Git revision (`changing_value_in_always_loaded_text`).
- R8: No credential, no private data and no name of a student stands in `content/`, which is public. A rule about safety, about the user's authority or about review that leaves the text is named in the pull request with its old place and with one of three things: the refusal that replaces it, shown by the output of a planted violation; its new place; or the reason why it is dropped. No file names the legacy memory service, Hindsight (`retired_memory_named`), because long-term memory is off until the user deploys it anew.
- R9: No evaluation suite gates a change of the text. The change passes `ci/check-content.py` and its review, and after delivery one session of each CLI that loads the file shows the new text in its own record.
- R10: The rules that only the user may change stay. In `content/AGENTS.md`: credentials, the sessions of other agents and global configuration, public repositories and private data, models only by the policy file and a reviewer of another model family, the programming languages, Korean to the user, what only the user can accept, long-term memory off, SSH host keys and the Tailscale boundary, the verified recovery copy before a deletion, and that an approval covers only the act it names. In the skills: what only the user can give, what always blocks a change, that a headless prompt is not recorded as words of the user, and that no secret or student name enters a prompt. `ci/check-content.py` looks for a few words of each in one line of its file (`owner_rule_missing`, the table `OWNER_RULES`); the sentence around them is free.
- R11: What the text quotes exists. In backticks and in fences, a verb of `ap`, the word after it and its long flags stand in the help text of the crate (`unknown_ap_command`, `unknown_ap_flag`); a function, a view and an action that a call of `ont` names stand in `ontology/work.schema.json` (`unknown_ontology_name`), and the call gives every required parameter and no unknown one (`quoted_call_parameters`, `quoted_call_malformed`); any other name with an underscore is a name of the schema or a literal of the source (`unknown_ontology_name`). A file, a section and a route that the text names exist (`route_to_missing_file`, `route_to_missing_reference`, `route_to_missing_section`, `broken_relative_link`, `unknown_readme_section`).

## Interface

`ci/check-content.py` holds R4 to R6, R10, R11 and the last sentence of R8, each with a test in `ci/test_check_content.py` that plants the fault. The rest of R8 and R9 are held by the reviewer of the change.

## Not included

- No check that a rule is followed: a rule that can be checked at the act belongs there and not in the text.
- No check that a quoted command does what the sentence says: the reviewer reads it.
