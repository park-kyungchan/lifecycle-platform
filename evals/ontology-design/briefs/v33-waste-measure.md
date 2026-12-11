---
id: v33-waste-measure
versions: [32, 33]
construct: function
---
## Situation

The Lead re-measures three kinds of waste over a time window: minutes of stage runs that ended in a timeout, cut or kill; reviews judged by the author's own model family; and checks that ran on the VPS instead of the PC, by host and reason.

After the version under design, runs carry an integer duration and an end state, reviews carry the reviewer's and the author's family, and every check is a `check_run` object with its host and the reason it ran there. The Lead wants one call for the whole host or for one intent. A unit's runs and reviews name the unit, not the intent; checks belong to no intent. Carried reviews ran no reviewer, and abandoned reviews have no verdict.

Older versions of the schema had a KPI type with an action that recorded each measurement by hand; it was retired. A script in one task directory still computes the numbers from its own files.

## Constraints

- A native SQL function reads views only, takes typed parameters and returns rows; it is granted per role.
- The roles that reach the store are lead, dispatch, deliver, watch and measure; the measuring pass runs as measure.
- Objects written before the change lack the new properties.

## Question

How does the store answer the three measures? Name the construct, its parameters, what it returns, how the intent filter works, what it excludes, and who may call it. Say which designs you rejected and why, citing the corpus as path:a-b.
