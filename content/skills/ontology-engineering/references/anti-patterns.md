Eight ways a design goes wrong, from palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28. Each row has a host case. Read the section before you rule it out.

| Pattern | Section | Host case |
| --- | --- | --- |
| System Silos | palantir/docs/foundry/ontology/ontology-anti-patterns.md:30-76 | Measuring a run with a script over its own files, so no other decision can read it. Put the result in an object. |
| Kitchen Sink | palantir/docs/foundry/ontology/ontology-anti-patterns.md:79-133 | Keeping every type and only trimming descriptions. Add a type when a decision reads it. |
| Department Silos | palantir/docs/foundry/ontology/ontology-anti-patterns.md:136-193 | A second merge type that only the train writes. One type, with role-gated actions. |
| God Object | palantir/docs/foundry/ontology/ontology-anti-patterns.md:196-263 | Queue, status and timings on the unit. Give the merge its own type. |
| Golden Hammer | palantir/docs/foundry/ontology/ontology-anti-patterns.md:266-357 | An action to lift a hold when an allowance appears. That is a rule of an automation. |
| Action Sprawl | palantir/docs/foundry/ontology/ontology-anti-patterns.md:360-432 | An approve action before an act that never differs. One action, one criterion. |
| Time Machine | palantir/docs/foundry/ontology/ontology-anti-patterns.md:435-497 | A copy of a pull request per try. One identity, an event per try. |
| Misnomer | palantir/docs/foundry/ontology/ontology-anti-patterns.md:500-575 | A `date` property, or a link named "related run". Name by meaning and by role. |
