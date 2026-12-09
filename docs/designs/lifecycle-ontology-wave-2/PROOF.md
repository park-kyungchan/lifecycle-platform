# Proof of wave 2's candidate work@33 on the engine (2026-12-09, synthetic data only), revision 3

Revision 2 answered the attack `design-review/wave-2/a1.md` (verdict repair); revision 3 answers its round 2,
`a2.md` (verdict repair: one blocking and four new findings): the intent filter through a unit (W4), abandoned reviews (W4),
a host-install word for a file that is not indexed (G7). Its counterexamples are now steps of the
suite: a host-install word used on another file, used twice, used off-store after the install, revoked after the install; a
request that grounds a word superseded; a word revoked and granted again; a check on an undeclared host.

Candidate: `make_v33.py v32.json v33.json waste.sql owner_words.sql relevels.sql` (v32 = lifecycle-platform 921fdb65
`ontology/work.schema.json`, sha256 eb3bb8a8). v33 sha256 56ea63e4.
- `ont schema check v33.json`: clean, checked against academy_memory, academy_read, work; pin version 33.
- `ont --sql-store store schema plan v33.json`: breaking no, uncovered 0, plan_sha256 595235b4 (`plan-v33.md`).
- Scratch store `store/` (v32 installed by file; roles.json admits lead, measure, deliver, dispatch for uid:0), seeded under
  v32 by `ont --sql-store store --now <t> action apply` with the list `seeds` of `suite.json`: hosts local and pc (synthetic
  nodes), holds H1 and H2 set 09:00Z, eleven synthetic requests (R1..R11; R2 unverified; R3 said before the holds; R4 kind
  preference; R11 verified with no record path; the others with a synthetic record path), four runs closed under v32 in
  states timeout, cut, killed, ok. The source installed_binaries was indexed so that start_install has targets: path,
  digest, size, mtime and mode of two installed binaries, no private data.
- Every case below is `ont --sql-store store scenario` with "schema": "v33.json" (the candidate installed on a private copy
  through its plan, all rolled back), now 2026-12-09T11:00:00Z, its steps the list `suite` of `suite.json` (W2 without the
  candidate). A refusal shows its code and the failed criteria.

G1 hold lift (role lead): refusal, the criteria of grant, way out, reuse, other hold, revoke and grant again

    lift_hold: REFUSED invalid_parameter /parameters/owner_word
    grant_owner_word: REFUSED submission_criteria ["words_unverified"]
    grant_owner_word: REFUSED submission_criteria ["words_unverified"]
    grant_owner_word: REFUSED submission_criteria ["word_before_hold"]
    grant_owner_word: REFUSED submission_criteria ["request_kind"]
    grant_owner_word: REFUSED submission_criteria ["act_unnamed"]
    grant_owner_word: REFUSED submission_criteria ["act_unnamed"]
    grant_owner_word: applied
    grant_owner_word: REFUSED submission_criteria ["word_given_already"]
    lift_hold: REFUSED submission_criteria ["word_other_hold"]
    lift_hold: applied
    lift_hold: REFUSED submission_criteria ["hold_not_active","word_not_granted"]
    grant_owner_word: applied
    revoke_owner_word: applied
    lift_hold: REFUSED submission_criteria ["word_not_granted"]
    grant_owner_word: applied
    lift_hold: applied
    fn sql_owner_words: [{"count":2,"key":"with_word","measure":"holds_lifted"},{"count":1,"key":"hold_lift/revoked","measure":"words"},{"count":2,"key":"hold_lift/used","measure":"words"}]

G2 grant by a role other than lead (role dispatch)

    grant_owner_word: REFUSED not_granted

G3 a request that grounds a word is not superseded (role lead)

    grant_owner_word: applied
    supersede_request: REFUSED submission_criteria ["request_grounds_word"]
    supersede_request: applied

G4 off-store acts (role lead): secret removal, deletion, key custody, bypass merge, a policy file installed by hand; a hold word used off-store

    use_owner_word: REFUSED rule_reference_unavailable
    grant_owner_word: REFUSED submission_criteria ["act_unnamed"]
    grant_owner_word: applied
    use_owner_word: REFUSED submission_criteria ["word_other_act"]
    use_owner_word: REFUSED submission_criteria ["word_other_target"]
    use_owner_word: applied
    use_owner_word: REFUSED submission_criteria ["word_not_granted"]
    use_owner_word: REFUSED rule_reference_unavailable
    grant_owner_word: applied
    use_owner_word: applied
    use_owner_word: REFUSED rule_reference_unavailable
    grant_owner_word: applied
    use_owner_word: applied
    use_owner_word: REFUSED rule_reference_unavailable
    grant_owner_word: applied
    use_owner_word: applied
    grant_owner_word: applied
    use_owner_word: applied
    grant_owner_word: applied
    use_owner_word: REFUSED submission_criteria ["in_store_act","word_other_target"]
    fn sql_owner_words: [{"count":1,"key":"bypass_merge/used","measure":"words"},{"count":1,"key":"deletion/used","measure":"words"},{"count":1,"key":"hold_lift/granted","measure":"words"},{"count":1,"key":"host_install/used","measure":"words"},{"count":1,"key":"key_custody/used","measure":"words"},{"count":1,"key":"secret_removal/used","measure":"words"}]

G5 host install by a Lead (role lead): refusal, a word for another file, the way out, reuse, use off-store and revoke after the install

    start_install: REFUSED submission_criteria ["install_needs_word"]
    grant_owner_word: REFUSED submission_criteria ["act_unnamed"]
    grant_owner_word: applied
    start_install: REFUSED submission_criteria ["install_needs_word"]
    start_install: applied
    start_install: REFUSED submission_criteria ["install_running","install_needs_word"]
    use_owner_word: REFUSED submission_criteria ["word_not_granted","word_other_target"]
    revoke_owner_word: REFUSED submission_criteria ["word_not_granted"]
    fn sql_owner_words: [{"count":1,"key":"with_word","measure":"installs_by_word"},{"count":1,"key":"host_install/used","measure":"words"}]

G6 host install by ap deliver (role deliver): no word needed

    start_install: applied

G7 a host-install word for a file that is not indexed (role lead)

    grant_owner_word: REFUSED submission_criteria ["unknown_artifact"]

W1 check_run ingest and measured stage records (role measure): absent exit code, fallback reason, one line twice, an undeclared host, a stage record with its end state

    record_check_run: applied
    record_check_run: applied
    record_check_run: applied
    record_check_run: already_applied
    record_check_run: REFUSED submission_criteria ["unknown_host"]
    record_session: applied
    fn sql_waste: [{"count":1,"key":"local/door_refused","measure":"checks_by_host","seconds":31},{"count":1,"key":"local/no_pc_in_policy","measure":"checks_by_host","seconds":95},{"count":1,"key":"pc","measure":"checks_by_host","seconds":30},{"count":1,"key":"cut","measure":"run_minutes","seconds":0},{"count":1,"key":"killed","measure":"run_minutes","seconds":0},{"count":2,"key":"timeout","measure":"run_minutes","seconds":2400}]

W2 the same ingest on v32 (no candidate)

    record_check_run: REFUSED not_granted

W3 timeout seconds, review families (closed, running not counted), an unknown family refused, an intent filter, row L (role lead)

    start_run: applied
    close_run: applied
    start_unit_review: applied
    start_unit_review: applied
    start_unit_review: REFUSED invalid_parameter /parameters/family
    close_unit_review: applied
    close_unit_review: applied
    fn sql_waste: [{"count":1,"key":"anthropic>anthropic","measure":"reviews_by_family","seconds":0},{"count":1,"key":"anthropic>google","measure":"reviews_by_family","seconds":0},{"count":1,"key":"cut","measure":"run_minutes","seconds":0},{"count":1,"key":"killed","measure":"run_minutes","seconds":0},{"count":2,"key":"timeout","measure":"run_minutes","seconds":2820}]
    fn sql_waste: []
    fn sql_relevels: {"carried_reviews":0,"merged_units":0,"packet_reviews":0}

W4 the intent filter over a unit of the intent; an abandoned review not counted (role lead)

    draft_intent: applied
    assume_intent: applied
    add_unit: applied
    start_run: applied
    close_run: applied
    start_unit_review: applied
    close_unit_review: applied
    start_unit_review: applied
    close_unit_review: applied
    fn sql_waste: [{"count":1,"key":"anthropic>google","measure":"reviews_by_family","seconds":0},{"count":1,"key":"timeout","measure":"run_minutes","seconds":600}]
    fn sql_waste: []

Rejected alternative (revision 1, run G6): consuming the install word by a modify rule on the optional word refuses every
apply where the word is absent (invalid_parameter, engine action.md R65, R69), so it would stop every install of ap deliver;
the candidate consumes it by the link install.owner_word and the criterion "none linked word_installs".

Notes on W: the timeout row counts runs closed under v32 (no duration: 0 seconds) beside runs closed or measured under v33;
record_session carries the stage record's end_state and duration_seconds, so a stage of ap run with no unit or intent (no
run object, specs/ap/run-object.md R13) is counted once ap measure sessions measures it. A running review is not counted;
an unknown family is refused by the value type. A native SQL function cannot subtract two UTC texts (store-sql.md R33, R34):
durations are integers written by the tool that knows them.

L: sql_relevels answers {"carried_reviews":0,"merged_units":0,"packet_reviews":0} on the scratch store (no merged unit
seeded): its form passed the engine at check and at run; its values are read on the real store after install.
