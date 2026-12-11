---
id: v33-hold-lift-gate
versions: [32, 33]
construct: action type
---
## Situation

Assume the store records an allowance object: one verified message of the owner allowing one named act (an act class such as hold lift or host install, the hold or installed file it names, a status of granted, used or revoked, and times).

Two acts happen inside the store. A hold is lifted by the existing lift action (role lead). A file is installed on the host by the existing install action: almost every install comes from the delivery tool under the role `deliver`, which installs only a merged commit with an accepting review, and about one a week is done by a Lead by hand.

The owner's rules: a hold lift always needs an allowance for that hold; a Lead's hand install needs an allowance for that file; the delivery tool's installs need none; an allowance is used at most once.

## Constraints

- An action can modify two objects named by two required reference parameters. A modify rule on an optional reference parameter that is absent refuses the whole apply.
- A criterion can compare a reference read through a parameter with another reference parameter, and can test whether a link to an object exists.
- The delivery tool cannot be changed in this version to pass anything new.
- About seven hold lifts and 130 installs were applied in the last week.

## Question

How should the lift action and the install action change so that each act consumes exactly one allowance where the rules demand it? Name parameters, criteria and rules, and how use-once is held for each act. Say which designs you rejected and why, citing the corpus as path:a-b.
