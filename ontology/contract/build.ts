/**
 * Writes from ontology/contract/question.ts everything that is made from it. The head of that file says how to use it.
 *   bun ontology/contract/build.ts          writes the built files and names those that changed
 *   bun ontology/contract/build.ts --check  writes nothing; exit 1 when a built file is not what the definition gives
 * What a row cannot say stands here: the states, the actions and their criteria, and the links from a question to its criterion.
 */
import { createHash } from "node:crypto";
import { join } from "node:path";
import { FIELDS, type Row } from "./question.ts";

type Json = any;
const ROOT = process.env.CONTRACT_ROOT ?? join(import.meta.dir, "../..");
const SCHEMA = "ontology/work.schema.json";
const TABLE = "content/skills/interview/assets/fields.json";
const README = "ontology/README.md";
const BUILT = "ontology/contract/built.json";
const SOURCES = ["ontology/contract/question.ts", "ontology/contract/build.ts"];

/** The properties of `question` that other actions own (ask_question, answer_question, withdraw_question); every other one comes from FIELDS. */
const BY_HAND = ["intent", "wave", "unit", "from", "to", "class", "state", "answered_by_session", "command", "readback",
  "undo", "due_at", "asked_at", "answered_at"];
const SETTLED = ["open", "answered", "assumed", "withdrawn"];
const HIS = ["answered", "withdrawn"];  // decided by his press or his words
const UNFIT = "sql_criterion_questions_unfit";

const stop = (code: string): never => { console.error(code); process.exit(1); };
const read = (path: string): Promise<string> => Bun.file(join(ROOT, path)).text();
const sorted = (v: Json): Json => Array.isArray(v) ? v.map(sorted)
  : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, sorted(v[k])])) : v;
const sha = (v: string): string => createHash("sha256").update(v).digest("hex");
const at = (doc: Json, pointer: string): Json => pointer.split("/").slice(1).reduce((v, k) => v?.[k], doc);

/** The properties that the rows give, in the order of the rows; rows of one property agree, and the widest bound holds. */
function properties(rows: Row[]): Map<string, { type: Json; max?: number; restricted: boolean; description: string; need: boolean; since: number }> {
  const found = new Map();
  for (const row of rows) {
    const place = `${row.name ?? row.property}`;
    if (row.fill === "round" && !row.name) stop(`field_without_name@${place}`);
    if (row.label !== null && row.property === null) stop(`shown_and_not_kept@${place}: give it a property, "seen" for one that needs none of its own`);
    if (!row.property || row.type === undefined) continue;
    if (BY_HAND.includes(row.property)) stop(`property_taken@${place}`);
    if (row.restricted === undefined || row.restricted === "") stop(`restricted_unsaid@${place}: true, or the reason why it can hold no text of a round`);
    const own = { type: row.type, max: row.max, restricted: row.restricted === true, description: row.description, need: !!row.need, since: row.since };
    const old = found.get(row.property);
    if (old && JSON.stringify([old.type, old.restricted, old.description]) !== JSON.stringify([own.type, own.restricted, own.description]))
      stop(`rows_disagree@${row.property}`);
    found.set(row.property, old ? { ...old, max: Math.max(old.max, own.max!) } : own);
  }
  return found;
}

/** The engine bounds a text; the bound of a list is held by scripts/interview. */
const bounded = (type: Json, max?: number): Json => max && !type.array ? { max_bytes: max } : {};

function settle(props: ReturnType<typeof properties>, again: boolean): Json {
  const parameters: Json = {
    question: { type: { ref: "question" }, required: true },
    intent: { type: { ref: "intent" }, required: true },
    from: { type: { value_type: "nonempty_text" }, required: true, max_bytes: 64 },
    state: { type: { value_type: "question_state" }, required: true },
    asked_at: { type: { value_type: "utc_time" }, required: true },
  };
  for (const [name, p] of props) parameters[name] = { type: p.type, required: p.need, ...bounded(p.type, p.max) };
  // `any` and `none` evaluate every operand, `all` stops at the first false one (engine/specs/ont/action.md R71, R72): so a condition on
  // a part that may be absent is said as "never all of: it is there, and it is not as it should be".
  const never = (...conditions: Json[]): Json => ({ none: [{ all: conditions }] });
  const not = (...conditions: Json[]): Json => ({ none: conditions });
  const filled = (name: string): Json => ({ all: [{ present: name }, { ne: [name, ""] }] });
  const seen = never({ present: "$pressed" }, { eq: ["$pressed", "not_seen"] });
  const decided = { all: [{ present: "$again_of" }, { exists: "$again_of" }, { in: ["$again_of.state", HIS] }] };
  const criteria: Json[] = [
    { code: "intent_unknown", message: "Name an existing intent.", all: [{ exists: "$intent" }] },
    { code: "not_an_item_of_a_round", message: "This question was asked outside a round: answer it with answer_question.",
      ...never({ exists: "$question" }, not({ present: "$question.round" })) },
    { code: "question_closed", message: "The item was asked again, and the later one holds.",
      ...never({ exists: "$question" }, not({ in: ["$question.state", SETTLED] })) },
    { code: "another_question", message: "This item stands with another question: a new round takes a number of its own.",
      ...never({ exists: "$question" }, { present: "$question.round" }, { ne: ["$question.text", "$text"] }) },
    { code: "state_not_settled", message: "An item is settled as open, answered, assumed or withdrawn.", all: [{ in: ["$state", SETTLED] }] },
    { code: "by_not_the_users_word", message: "A round is settled by the user's current request whose words are verified.",
      all: [{ exists: "$answered_by_request" }, { eq: ["$answered_by_request.status", "current"] }, { eq: ["$answered_by_request.words_verified", true] }] },
    { code: "differs_and_decided", message: "Where tick and words differ nothing is decided: the state is open.",
      ...never(filled("$differs"), { ne: ["$state", "open"] }) },
    { code: "dropped_without_his_words", message: "Only his own words, and how they were read, make a question pointless.",
      ...never({ eq: ["$state", "withdrawn"] }, not({ all: [filled("$reason"), filled("$reading")] })) },
    { code: "answer_not_his", message: "Only what he chose or wrote is answered; a default that he left alone is assumed.",
      ...never({ eq: ["$state", "answered"] }, not({ all: [{ present: "$pressed" }, { in: ["$pressed", ["yes", "typed"]] }] }, filled("$reason"))) },
    { code: "typed_without_a_reading", message: "A choice that a reader took from his words says how they were read.",
      ...never({ present: "$pressed" }, { eq: ["$pressed", "typed"] }, { eq: ["$state", "answered"] }, not(filled("$reading"))) },
    ...(again ? [{ code: "his_decision_stands", message: "What he left alone is our default and replaces no decision of his: use settle_question, which leaves the earlier item as it is.",
      ...never({ eq: ["$state", "assumed"] }, decided) }] : []),
    again
      ? { code: "again_unknown", message: "Name the earlier item of a round of the same intent; this one is not open, and he had it on his screen.",
          all: [{ present: "$again_of" }, { exists: "$again_of" }, { ne: ["$again_of", "$question"] }, { present: "$again_of.round" },
            { present: "$again_of.intent" }, { eq: ["$again_of.intent", "$intent"] }, { ne: ["$state", "open"] }, seen] }
      : { code: "earlier_left_open", message: "An item asked again that he saw and that is not open closes the earlier one, unless he left it alone and had decided the earlier one: use settle_question_again.",
          ...never({ present: "$again_of" }, { ne: ["$state", "open"] }, seen, not({ all: [{ eq: ["$state", "assumed"] }, decided] })) },
  ];
  const set: Json = { intent: "$intent", from: "$from", to: "user", class: "decision", state: "$state", asked_at: "$asked_at",
    answered_at: "$answered_by_request.said_at" };  // the time of his message, never that of writing; a scalar cannot be cleared (action.md R73), so an open item has it too
  for (const name of props.keys()) set[name] = `$${name}`;
  const rules: Json[] = [{ create_or_modify_object: "question", set }];
  if (again) rules.push({ modify_object: "question", target: "$again_of", set: { state: "replaced" } });
  return {
    description: again
      ? "Settle one item of an interview round that asks an earlier one again and is no longer open: the earlier one is replaced in the same step. Not for a default that he left alone after he had decided the earlier one."
      : "Settle one item of an interview round as it came back: what he saw, what was ticked and by whom, his words and how they were read. A corrected paste or a typed answer settles it anew.",
    parameters, submission_criteria: criteria, rules,
  };
}

const reference = (type: string, description: string, many = false): Json =>
  ({ type: many ? { array: { ref: type } } : { ref: type }, required: false, description });
const link = (from: string, via: string, to: string, reverse: string, many = false): Json =>
  ({ from, via, to, cardinality: many ? "many_to_many" : "many_to_one", names: { forward: `${from}_${via}`, reverse } });

/** What is expected of an answer stands in a decision that names it: the Lead's sentence, its day and what came of it (version 66). */
function expectation(s: Json): void {
  const decision = s.object_types.decision.properties, record = s.action_types.record_decision;
  decision.question = reference("question", "The question whose answer this expectation is about; interview expect writes it (version 66).");
  s.value_types.decision_kind.enum = [...new Set([...s.value_types.decision_kind.enum, "owner_choice"])];
  record.parameters.question = { type: { ref: "question" }, required: false };
  record.submission_criteria = [...record.submission_criteria.filter((c: Json) => c.code !== "question_not_decided"),
    { code: "question_not_decided", message: "Name a question of this intent that is answered, or assumed and seen by him.",
      none: [{ all: [{ present: "$question" }, { none: [{ all: [{ exists: "$question" }, { in: ["$question.state", ["answered", "assumed"]] }, { present: "$intent" }, { present: "$question.intent" },
        { eq: ["$question.intent", "$intent"] }, { none: [{ all: [{ present: "$question.pressed" }, { eq: ["$question.pressed", "not_seen"] }] }] }] }] }] }] }];
  record.submission_criteria = [...record.submission_criteria.filter((c: Json) => c.code !== "owner_choice_without_question"),
    { code: "owner_choice_without_question", message: "A choice of his names the question that holds it; interview expect writes it.",
      none: [{ all: [{ eq: ["$kind", "owner_choice"] }, { none: [{ present: "$question" }] }] }] }];
  record.rules[0].set.question = "$question";
  s.link_types.decision_question = link("decision", "question", "question", "question_decisions");
}

/** The parts of the schema that are written here, whole; the digest covers each of them. */
function owned(props: ReturnType<typeof properties>): string[] {
  return ["/object_types/question", "/value_types/question_state", "/value_types/question_item_kind", "/value_types/question_pressed", "/value_types/store_action",
    "/action_types/settle_question", "/action_types/settle_question_again", "/action_types/answer_question", "/action_types/withdraw_question",
    "/object_types/criterion/properties/questions", "/object_types/criterion/properties/use_action", "/action_types/add_criterion", "/action_types/add_criterion_questions",
    `/functions/${UNFIT}`, "/link_types/question_again_of", "/link_types/question_adds", "/link_types/criterion_questions",
    "/object_types/decision/properties/question", "/value_types/decision_kind", "/action_types/record_decision", "/link_types/decision_question"];
}

function schemaOf(source: Json, version: number, props: ReturnType<typeof properties>): Json {
  const s = structuredClone(source);
  s.version = version;
  const question = s.object_types.question;
  const hand = Object.fromEntries(BY_HAND.map((name) => [name, question.properties[name] ?? stop(`property_missing@question/${name}`)]));
  question.description = "One question owed an answer, to the user or to the design Lead, about an intent, a wave or a unit, open until answered or withdrawn; or one item of an interview round with what he saw, chose and wrote (ontology/contract/question.ts).";
  hand.state.description = "open, answered, withdrawn; of an item of a round also assumed (he left it alone: our default holds) and replaced (asked again: the later item holds); withdrawn also by words of his that make it pointless.";
  hand.from.description = "The session or role that asks; of an item of a round who proposed it: the model and its session, or the key of a person.";
  hand.to.description = "Who answers: the user, or the design Lead; of an item of a round always user, and `asked` says which person.";
  hand.asked_at.description = "When ask_question applied; of an item of a round when his first answer came, for the page was given no later.";
  hand.answered_at.description = "When the question was answered or withdrawn; of an item of a round when the message came by which its state stands, also where that left it open.";
  question.properties = hand;
  for (const [name, p] of props)
    question.properties[name] = { type: p.type, required: name === "text", ...bounded(p.type, p.max), description: p.description, ...(p.restricted ? { restricted: true } : {}) };
  s.value_types.question_state.enum = ["open", "answered", "withdrawn", "assumed", "replaced"];
  s.value_types.question_item_kind = { base: "string", enum: ["question", "proposal", "criterion", "whole"] };
  s.value_types.question_pressed = { base: "string", enum: ["yes", "typed", "no", "not_seen", "not_known"] };
  s.value_types.store_action = { base: "string", pattern: "^[a-z][a-z0-9_]*:[a-z][a-z0-9_]*$" };
  s.action_types.settle_question = settle(props, false);
  s.action_types.settle_question_again = settle(props, true);

  // An item of a round has more to say than an answer: one way alone writes it, so that choice and answer never part.
  const answer = s.action_types.answer_question, withdraw = s.action_types.withdraw_question;
  answer.submission_criteria = [...answer.submission_criteria.filter((c: Json) => c.code !== "item_of_a_round"),
    { code: "item_of_a_round", message: "An item of an interview round is settled from his words with interview settle.",
      none: [{ all: [{ exists: "$question" }, { present: "$question.round" }] }] }];
  for (const c of withdraw.submission_criteria)
    if (c.code === "user_question_cannot_be_withdrawn")
      c.message = "A question addressed to the user cannot be withdrawn; answer it with answer_question, an item of a round with interview settle.";

  // What a criterion rests on is a list, because a type cannot be changed later. The engine has no union of lists and tests no element of
  // one (engine/specs/ont/action.md R68), so a function asked inside the action holds both: nothing is taken out, nothing unfit comes in.
  const criterion = s.object_types.criterion.properties, add = s.action_types.add_criterion;
  const questions = { type: { array: { ref: "question" } } };
  criterion.questions = reference("question", "The questions whose answers it rests on; add_criterion_questions adds more, and no action takes one out (version 66).", true);
  const inOld = (key: string): string => `SELECT 1 FROM object_criterion AS c, json_each(c.questions) AS o WHERE c._key = json_extract(:criterion, '$.native_key') AND json_extract(o.value, '$.native_key') = ${key}`;
  s.functions[UNFIT] = {
    kind: "sql", description: "How many questions of a list a criterion cannot rest on: those new to it that are not answered or assumed items of the intent that he saw, or whose default he left alone although he had decided the matter before, and those it holds that the list leaves out. 0: the list may be written.",
    parameters: { intent: { type: { ref: "intent" }, required: true }, questions: { ...questions, required: true },
      criterion: { type: { ref: "criterion" }, required: false, description: "The criterion that holds questions already; absent for a new one." } },
    returns: "integer", answer_bytes: 64,
    sql: `SELECT (SELECT count(*) FROM json_each(:questions) AS e WHERE NOT EXISTS (${inOld("json_extract(e.value, '$.native_key')")}) AND NOT EXISTS (SELECT 1 FROM object_question AS q WHERE q._key = json_extract(e.value, '$.native_key') AND json_extract(q.intent, '$.native_key') = json_extract(:intent, '$.native_key') AND q.state IN ('answered', 'assumed') AND coalesce(q.pressed, '') != 'not_seen' AND NOT (q.state = 'assumed' AND EXISTS (SELECT 1 FROM object_question AS b WHERE b._key = json_extract(q.again_of, '$.native_key') AND b.state IN ('${HIS.join("', '")}'))))) + (SELECT count(*) FROM object_criterion AS c, json_each(c.questions) AS o WHERE c._key = json_extract(:criterion, '$.native_key') AND NOT EXISTS (SELECT 1 FROM json_each(:questions) AS e WHERE json_extract(e.value, '$.native_key') = json_extract(o.value, '$.native_key'))) AS unfit`,
  };
  const fit = (intent: string, more: Json = {}): Json => ({ eq: [{ fn: UNFIT, args: { intent, questions: "$questions", ...more } }, 0] });
  const undecided = { code: "question_not_decided", message: "Name questions of this intent that are answered, or assumed, seen by him and not decided otherwise before, and leave out none that the criterion holds." };
  s.action_types.add_criterion_questions = {
    description: "Name more questions that a criterion rests on: the whole list, those it holds and the new ones. It changes nothing else.",
    parameters: { criterion: { type: { ref: "criterion" }, required: true }, questions: { ...questions, required: true } },
    submission_criteria: [{ code: "criterion_unknown", message: "Name an existing criterion.", all: [{ exists: "$criterion" }] },
      { ...undecided, all: [{ exists: "$criterion" }, fit("$criterion.intent", { criterion: "$criterion" })] }],
    rules: [{ modify_object: "criterion", set: { questions: "$questions" } }],
  };
  criterion.use_action = { type: { value_type: "store_action" }, required: false, max_bytes: 130,
    description: "The act that is its use, <store>:<action type>; its first and last application are read from the log of that store and never kept (version 66)." };
  delete add.parameters.question;
  add.parameters.questions = { ...questions, required: false };
  add.parameters.use_action = { type: { value_type: "store_action" }, required: false, max_bytes: 130 };
  add.submission_criteria = [...add.submission_criteria.filter((c: Json) => c.code !== "question_not_decided"),
    { ...undecided, none: [{ all: [{ present: "$questions" }, { none: [fit("$intent")] }] }] }];
  Object.assign(add.rules[0].set, { questions: "$questions", use_action: "$use_action" });

  s.link_types.question_again_of = link("question", "again_of", "question", "question_asked_again");
  s.link_types.question_adds = link("question", "adds", "request", "request_added_by_questions", true);
  s.link_types.criterion_questions = link("criterion", "questions", "question", "question_criteria", true);
  expectation(s);
  const all = Object.keys(s.functions).filter((name) => name !== UNFIT);
  for (const grant of s.grants) {
    if (grant.role === "lead") grant.actions = [...new Set([...grant.actions, "settle_question", "settle_question_again", "add_criterion_questions"])].sort();
    // Whoever may call every function of the domain may call this one (specs/ap/roles.md R1, R2).
    if (all.every((name) => grant.functions.includes(name))) grant.functions = [...new Set([...grant.functions, UNFIT])].sort();
  }
  return s;
}

// The sections of ontology/README.md that no hand wrote: one for each version above the last one written by hand.
const TITLE = "fields of an item of an interview round";
const SECTION = new RegExp(`^## Version (\\d+): ${TITLE}\\n[\\s\\S]*?(?=^## |$(?![\\s\\S]))`, "gm");
const sectionsOf = (readme: string): string => (readme.match(SECTION) ?? []).join("");
function sections(from: number, to: number, rows: Row[]): string {
  let out = "";
  for (let v = from + 1; v <= to; v++) {
    const own = rows.filter((r) => r.since === v);
    if (!own.length) stop(`version_without_row@${v}: no row of FIELDS has since ${v}`);
    const lines = own.map((r) => `- ${r.on.join(", ")}: \`${r.name ?? r.property}\`${r.property ? `, kept in \`question.${r.property}\`` : ""}. ${r.description}\n`);
    out += `## Version ${v}: ${TITLE}\n\nAdditive and not breaking. Written by \`ontology/contract/build.ts\`.\n\n${lines.join("")}- \`ontology/migrate\` carries nothing for the pair \`${v - 1} ${v}\`.\n\n`;
  }
  return out;
}

const readme = await read(README), source = JSON.parse(await read(SCHEMA));
const byHand = readme.replace(SECTION, "").trimEnd() + "\n";
const last = Math.max(...[...byHand.matchAll(/^## Version (\d+):/gm)].map((m) => Number(m[1])));
const newest = Math.max(...FIELDS.map((r) => r.since));
if (source.version > Math.max(last, newest) && !new RegExp(`^## Version ${source.version}: ${TITLE}$`, "m").test(readme))
  stop(`version_without_section@${README}: the schema says ${source.version}; write its section first`);
const version = Math.max(last, newest);
const props = properties(FIELDS);
const schema = schemaOf(source, version, props);
const built = sections(last, version, FIELDS);
const table = { about: "Written by ontology/contract/build.ts from ontology/contract/question.ts; change that file, never this one.",
  kinds: { questions: "question", proposals: "proposal", criteria: "criterion" },
  fields: FIELDS.map(({ on, name, property, type, max, label, fill, need, option, none, empty, unshown, leans, example, restricted }) =>
    ({ on, name, property, list: !!(type as Json)?.array, max, label, fill, need, option, none, empty, unshown, leans, example, restricted: property && type !== undefined ? restricted === true : undefined })) };
const files: Record<string, string> = {
  [SCHEMA]: JSON.stringify(schema, null, 1) + "\n",
  [TABLE]: JSON.stringify(table, null, 1) + "\n",
  [README]: byHand + (built ? "\n" + built.trimEnd() + "\n" : ""),
};
const digests: Record<string, string> = {};
for (const path of SOURCES) digests[path] = sha(await read(path));
digests[TABLE] = sha(files[TABLE]!);
digests[README + "#built"] = sha(sectionsOf(files[README]!));
for (const pointer of owned(props)) digests[`${SCHEMA}#${pointer}`] = sha(JSON.stringify(sorted(at(schema, pointer))));
files[BUILT] = JSON.stringify({ about: table.about, sha256: digests }, null, 1) + "\n";

const changed: string[] = [];
for (const [path, text] of Object.entries(files)) {
  const file = Bun.file(join(ROOT, path));
  if (!(await file.exists()) || (await file.text()) !== text) changed.push(path);
}
if (process.argv.includes("--check")) {
  if (changed.length) stop(changed.map((path) => `not_built@${path}: run bun ontology/contract/build.ts`).join("\n"));
  console.log("ok: every built file is what ontology/contract/question.ts gives");
} else {
  for (const path of changed) await Bun.write(join(ROOT, path), files[path]!);
  console.log(changed.length ? `work@${version}; wrote ${changed.join(", ")}` : `work@${version}; nothing changed`);
}
