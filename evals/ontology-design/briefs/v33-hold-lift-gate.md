---
id: v33-hold-lift-gate
versions: [32, 33]
construct: action type
---
## Situation

Assume the store records an allowance object: one verified message of the owner allowing one named act (an act class such as hold lift or host install, the hold or installed file it names, a status of granted, used or revoked, and times). The Lead grants an allowance through an action of its own; that part is settled.

Two acts happen inside the store. A hold is lifted by the existing lift action, granted to the role lead; the hold records its status and the reason of its lift. A file is installed on the host by the existing install action, which creates one install object per attempt and is granted to the roles lead and deliver. Almost every install comes from the delivery tool, the only caller that applies under the role `deliver`, which installs only a merged commit with an accepting review; about one install a week is done by a Lead by hand.

The owner's rules: a hold lift always needs an allowance for that hold; a Lead's hand install needs an allowance for that file; the delivery tool's installs need none; an allowance is used at most once. The Lead wants to read, from a lifted hold, which allowance lifted it and when, and, from an allowance, which install used it, if any.

## Constraints

- An action can modify two objects named by two required reference parameters. A modify rule on an optional reference parameter that is absent refuses the whole apply.
- A rule that creates an object can set a reference property from an optional parameter; when that parameter is absent the property stays empty and the apply goes on. A reference property set on an object is a link that later criteria can follow.
- A criterion can compare a reference read through a parameter with another reference parameter, can test whether a link to an object exists, and can test the role the caller applies under. Tests join with all, any and none.
- A grant names whole actions for a role; it cannot ask one role for a parameter that another role may omit.
- The delivery tool cannot be changed in this version to pass anything new.
- About seven hold lifts and 130 installs were applied in the last week.

## Question

How should the lift action and the install action change so that each act consumes exactly one allowance where the rules demand it? Name parameters, criteria and rules, and how use-once is held for each act. Say which designs you rejected and why, citing the corpus as path:a-b.
