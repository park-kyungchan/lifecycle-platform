/**
 * Writes from ontology/contract/question.ts everything that is made from it. The head of that file says how to use it.
 *   bun ontology/contract/build.ts          writes the built files and names those that changed
 *   bun ontology/contract/build.ts --check  writes nothing; exit 1 when a built file is not what the definition gives
 * What a row cannot say stands here: the states, the two actions and their criteria, and the links from a question to its
 * criterion and on to a review and a merge.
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
const BY_HAND = ["intent", "wave", "unit", "from", "to", "class", "state", "default_answer", "answered_by_session", "command", "readback",
  "undo", "due_at", "asked_at", "answered_at"];
const SETTLED = ["open", "answered", "assumed"];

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
  const criteria: Json[] = [
    { code: "intent_unknown", message: "Name an existing intent.", all: [{ exists: "$intent" }] },
    { code: "not_an_item_of_a_round", message: "This question was asked outside a round: answer it with answer_question.",
      ...never({ exists: "$question" }, not({ present: "$question.round" })) },
    { code: "question_closed", message: "The item was asked again and answered there, or withdrawn.",
      ...never({ exists: "$question" }, not({ in: ["$question.state", SETTLED] })) },
    { code: "state_not_settled", message: "An item is settled as open, answered or assumed.", all: [{ in: ["$state", SETTLED] }] },
    { code: "by_not_the_users_word", message: "A round is settled by the user's current request whose words are verified.",
      all: [{ exists: "$answered_by_request" }, { eq: ["$answered_by_request.status", "current"] }, { eq: ["$answered_by_request.words_verified", true] }] },
    { code: "differs_and_decided", message: "Where tick and words differ nothing is decided: the state is open.",
      ...never(filled("$differs"), { ne: ["$state", "open"] }) },
    { code: "answer_not_his", message: "Only what he chose or wrote is answered; a default that he left alone is assumed.",
      ...never({ eq: ["$state", "answered"] }, not({ all: [{ present: "$pressed" }, { eq: ["$pressed", "yes"] }] }, filled("$reason"))) },
    again
      ? { code: "again_unknown", message: "Name the earlier item of a round of the same intent, and answer this one.",
          all: [{ present: "$again_of" }, { exists: "$again_of" }, { ne: ["$again_of", "$question"] }, { present: "$again_of.round" },
            { present: "$again_of.intent" }, { eq: ["$again_of.intent", "$intent"] }, { ne: ["$again_of.state", "withdrawn"] }, { eq: ["$state", "answered"] }] }
      : { code: "earlier_left_open", message: "An answer to an item asked again closes the earlier one: use settle_question_again.",
          ...never({ present: "$again_of" }, { eq: ["$state", "answered"] }) },
  ];
  const set: Json = { intent: "$intent", from: "$from", to: "user", class: "decision", state: "$state", asked_at: "$asked_at" };
  for (const name of props.keys()) set[name] = `$${name}`;
  const rules: Json[] = [{ create_or_modify_object: "question", set }];
  if (again) rules.push({ modify_object: "question", target: "$again_of", set: { state: "replaced" } });
  return {
    description: again
      ? "Settle one item of an interview round that asks an earlier one again and was answered: the earlier one is replaced in the same step."
      : "Settle one item of an interview round as it came back: what he saw, what was ticked and by whom, his words and how they were read. A corrected paste settles it anew.",
    parameters, submission_criteria: criteria, rules,
  };
}

const reference = (type: string, description: string, many = false): Json =>
  ({ type: many ? { array: { ref: type } } : { ref: type }, required: false, description });
const link = (from: string, via: string, to: string, reverse: string, many = false): Json =>
  ({ from, via, to, cardinality: many ? "many_to_many" : "many_to_one", names: { forward: `${from}_${via}`, reverse } });
const CRITERIA = { description: "The criteria that the change serves (version 66)." };

/** The parts of the schema that are written here, whole; the digest covers each of them. */
function owned(props: ReturnType<typeof properties>): string[] {
  return ["/object_types/question", "/value_types/question_state", "/value_types/question_item_kind", "/value_types/question_pressed", "/value_types/store_action",
    "/action_types/settle_question", "/action_types/settle_question_again", "/object_types/criterion/properties/question",
    "/object_types/criterion/properties/use_action", "/action_types/add_criterion", "/object_types/review/properties/criteria",
    "/object_types/merge/properties/criteria", "/link_types/question_again_of", "/link_types/question_adds", "/link_types/criterion_question",
    "/link_types/review_criteria", "/link_types/merge_criteria"];
}

function schemaOf(source: Json, version: number, props: ReturnType<typeof properties>): Json {
  const s = structuredClone(source);
  s.version = version;
  const question = s.object_types.question;
  const hand = Object.fromEntries(BY_HAND.map((name) => [name, question.properties[name] ?? stop(`property_missing@question/${name}`)]));
  question.description = "One question owed an answer, to the user or to the design Lead, about an intent, a wave or a unit, open until answered or withdrawn; or one item of an interview round with what he saw, chose and wrote (ontology/contract/question.ts).";
  hand.state.description = "open, answered, withdrawn; of an item of a round also assumed (he left it alone: our default holds) and replaced (asked again and answered there).";
  hand.asked_at.description = "When ask_question applied; of an item of a round when his first answer came, for the page was given no later.";
  hand.answered_at.description = "When the question was answered or withdrawn. Not set for an item of a round: see said_at of answered_by_request.";
  question.properties = hand;
  for (const [name, p] of props)
    question.properties[name] = { type: p.type, required: name === "text", ...bounded(p.type, p.max), description: p.description, ...(p.restricted ? { restricted: true } : {}) };
  s.value_types.question_state.enum = ["open", "answered", "withdrawn", "assumed", "replaced"];
  s.value_types.question_item_kind = { base: "string", enum: ["question", "proposal", "criterion", "whole"] };
  s.value_types.question_pressed = { base: "string", enum: ["yes", "no", "not_known"] };
  s.value_types.store_action = { base: "string", pattern: "^[a-z][a-z0-9_]*:[a-z][a-z0-9_]*$" };
  s.action_types.settle_question = settle(props, false);
  s.action_types.settle_question_again = settle(props, true);

  const criterion = s.object_types.criterion.properties, add = s.action_types.add_criterion;
  criterion.question = reference("question", "The question whose answer it came from (version 66).");
  criterion.use_action = { type: { value_type: "store_action" }, required: false, max_bytes: 130,
    description: "The act that is its use, <store>:<action type>; its first and last application are read from the log of that store and never kept (version 66)." };
  add.parameters.question = { type: { ref: "question" }, required: false };
  add.parameters.use_action = { type: { value_type: "store_action" }, required: false, max_bytes: 130 };
  add.submission_criteria = [...add.submission_criteria.filter((c: Json) => c.code !== "question_not_decided"),
    { code: "question_not_decided", message: "Name a question of this intent that is answered or assumed.",
      none: [{ all: [{ present: "$question" }, { none: [{ all: [{ exists: "$question" }, { in: ["$question.state", ["answered", "assumed"]] },
        { present: "$question.intent" }, { eq: ["$question.intent", "$intent"] }] }] }] }] }];
  Object.assign(add.rules[0].set, { question: "$question", use_action: "$use_action" });
  s.object_types.review.properties.criteria = reference("criterion", CRITERIA.description, true);
  s.object_types.merge.properties.criteria = reference("criterion", CRITERIA.description, true);

  s.link_types.question_again_of = link("question", "again_of", "question", "question_asked_again");
  s.link_types.question_adds = link("question", "adds", "request", "request_added_by_questions", true);
  s.link_types.criterion_question = link("criterion", "question", "question", "question_criteria");
  s.link_types.review_criteria = link("review", "criteria", "criterion", "criterion_reviews", true);
  s.link_types.merge_criteria = link("merge", "criteria", "criterion", "criterion_merges", true);
  for (const grant of s.grants)
    if (grant.role === "lead") grant.actions = [...new Set([...grant.actions, "settle_question", "settle_question_again"])].sort();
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
  fields: FIELDS.map(({ on, name, property, type, max, label, fill, need, example, restricted }) =>
    ({ on, name, property, list: !!(type as Json)?.array, max, label, fill, need, example, restricted: property && type !== undefined ? restricted === true : undefined })) };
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
