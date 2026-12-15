# Ontology design cases

The design cases of `specs/evals/ontology.md` R8: each is a brief (`briefs/<id>.md`), a rubric (`rubrics/<id>.md`) and a row of `index.json`, cut from a real change of `ontology/work.schema.json`. `evals/batch/design` answers, judges and scores them (R13 to R16).

## Repairs

<!-- repaired: oec-brief-repair -->

Every baseline model named each case's construct, yet every sample of three cases failed its rubric: each brief hid a fact the rubric's points depend on. The constructs, versions and corpus ranges stay as they were, so `index.json` is unchanged.

- `v33-hold-lift-gate`: the brief now says that a criterion can test the caller's role, that a create rule leaves a reference empty for an absent optional parameter without refusing, that a grant cannot vary a parameter by role, and what the Lead reads from a hold and an allowance. The rubric credits one install action whose criterion branches on the role, and says why a second install action for hand installs is not the decision.
- `v34-merge-attempts`: the brief now says that the hosting service owns pull requests and the store keeps no copy of them, that an install object exists, that the Lead stops merging on a branch with a hold, and how the engine orders two actions applied at once. The rubric says why there is no pull request type and why the branch's active reference holds one attempt at a time.
- `v36-carried-review-fields`: the brief now says why the runtime and the author's run are copied too (a carried review reads like the review it carries), that carries chain, and that a value the caller passes is a claim. The rubric splits the copy's points into the three fields the merge reads and the two kept for parity.
