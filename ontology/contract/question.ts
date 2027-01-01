/**
 * The one definition of an item of an interview round: what the round file holds, what the page shows, what the store keeps.
 * This head is all that you need to add, change or take out a field.
 * ADD A FIELD
 *   1. Write one row into FIELDS below; its place is its place on the page. `since` is the next free version of the work
 *      schema (one more than `version` in ontology/work.schema.json), unless that version is not merged yet.
 *   2. Run `bun ontology/contract/build.ts`. It writes, and you commit with the row:
 *        ontology/work.schema.json                     the property, the parameter of both settle actions, its `set`, the version
 *        content/skills/interview/assets/fields.json   the table that scripts/interview and the page read
 *        ontology/README.md                            the section of the new version, when no hand wrote one
 *        ontology/contract/built.json                  the digests by which ci/test_interview_definition.py sees a lone change
 *   3. `./check quick`, then `ontology/try ontology/work.schema.json`; its table goes into the pull request, with the line of
 *      `palantir/docs/` that the field rests on (ci/check-ontology-pr.py asks for it).
 *   Nothing else names a field: `interview form`, `check`, `settle` and `thread` and the plain page go through the table.
 *   Take it out the same way: remove the row, build. Once a version is merged, its property stays (a removal is breaking).
 *
 * A ROW
 *   on          the kinds of item that have it: question, proposal, criterion, whole (his words on the whole round).
 *   name        its name in r<N>.json, when the round file holds it; else null. `example`: what `interview form` prints there.
 *   property    its property of the object type `question`. "seen" is shared: a labelled row without a property of its own stands
 *               there as "label: value", so what he saw is kept whole. null: kept nowhere (a heading, a mark).
 *   type, max   as ontology/work.schema.json writes them; max counts bytes, Korean three to a letter. The engine bounds no
 *               list, so scripts/interview does. Both are left out with "seen" and null, but for a max of the text itself.
 *   restricted  true for everything that can hold text of a round or a person. Else a reason why it cannot: build.ts refuses
 *               a text that says neither.
 *   label       the Korean words above it on the page, or null: then the page does not show it. A label is read by him: plain
 *               words, as the skill report says. A labelled field is part of the wording an old answer is held against.
 *   fill        who fills it: round (the round file), answer (the copied text), reading (the readings file), program.
 *   need        true: every round has it. "check": `interview check` alone asks for it. "design": the same, for design and plan.
 *   option      true: its value is the index of an option, or a list of them; `none` says the words for the value "none".
 *   empty       what he reads for the value "none found in <where>", with the place for {}; an empty one or a bare "none" is refused.
 *   unshown     its value may be null in a round asked by message: it was not shown to him. The words by which `seen` names it then.
 *   leans       true: it leans him, so a question to answer first hides it until he has answered.
 *
 * WHAT A FIELD CANNOT DO HERE
 *   What is expected of an answer, until when, and what came of it have no row: decision.question and criterion.questions hold them.
 *   A field with fill "round" needs no other line. One with another fill also needs its line in `rows_of` of
 *   content/skills/interview/scripts/interview, which is where the answer is read; build.ts cannot invent that.
 *   A state, a criterion of an action or a new action is a change of build.ts itself, and needs a reviewed design.
 */
export type Kind = "question" | "proposal" | "criterion" | "whole";
export type Row = {
  on: Kind[]; name: string | null; property: string | null; type?: unknown; max?: number; restricted?: true | string;
  label: string | null; fill: "round" | "answer" | "reading" | "program"; need?: true | "check" | "design"; option?: true; none?: string; empty?: string; unshown?: string; leans?: true; example?: unknown;
  description: string; since: number;
};

const ITEMS: Kind[] = ["question", "proposal", "criterion"];
const ALL: Kind[] = [...ITEMS, "whole"];
const text = { value_type: "nonempty_text" };
const list = { array: "string" };
const DEFAULT = "The answer taken when none comes by due_at; of an item of a round what we recommended, in the same form as `answer`.";

export const FIELDS: Row[] = [
  // What stands on the page. The title of an item is its `text`, which work@65 had already.
  { on: ["question"], name: "ask", property: "text", type: text, max: 1200, restricted: true, label: null, fill: "round", need: true,
    example: "a question?", description: "The question in words.", since: 42 },
  { on: ["proposal"], name: "name", property: "text", type: text, max: 1200, restricted: true, label: null, fill: "round", need: true,
    example: "a function he did not ask for", description: "The question in words.", since: 42 },
  { on: ["criterion"], name: "text", property: "text", type: text, max: 600, restricted: true, label: null, fill: "round", need: true,
    example: "one claim that can be checked", description: "The question in words.", since: 42 },
  { on: ["question", "criterion"], name: "group", property: null, label: null, fill: "round", example: "a heading",
    description: "The heading it stands under.", since: 66 },
  { on: ["proposal"], name: "text", property: "seen", label: "얻는 것", fill: "round", need: true, example: "what he gets from it",
    description: "What the proposal gives him.", since: 66 },
  { on: ["question"], name: "why", property: "seen", label: "왜 묻나", fill: "round", need: true, example: "what hangs on the answer",
    description: "What hangs on the answer.", since: 66 },
  { on: ["question"], name: "show", property: "seen", label: "무엇이 달라지나", fill: "round", need: "design",
    example: "in design and plan: what he does or sees differently", description: "What he does or sees differently.", since: 66 },
  { on: ["criterion"], name: "pass", property: "seen", label: "맞는 경우", fill: "round", need: true, example: "a case that passes",
    description: "A case that passes.", since: 66 },
  { on: ["criterion"], name: "fail", property: "seen", label: "틀린 경우", fill: "round", need: true, example: "a case that fails",
    description: "A case that fails.", since: 66 },
  { on: ["question"], name: "options", property: "options", type: list, max: 6000, restricted: true, label: "고를 수 있는 것", fill: "round",
    example: ["one", "other"], description: "The options as he saw them, in their order.", since: 66 },
  { on: ["question"], name: "shows", property: "seen", label: "고르면", fill: "round", example: ["what follows from one", "what follows from other"],
    description: "What follows from each option, in the order of the options.", since: 66 },
  { on: ["question"], name: "default", property: "default_answer", type: "string", max: 1200, restricted: true, label: "추천", fill: "round", option: true, leans: true, example: 0,
    description: DEFAULT, since: 42 },
  { on: ["question"], name: "because", property: "seen", label: "추천하는 까닭", fill: "round", leans: true, unshown: "추천하는 까닭", example: "why we recommend it",
    description: "Our reason for the recommendation.", since: 66 },
  { on: ["question"], name: "against", property: "seen", label: "추천에 반대되는 점", fill: "round", need: "check", leans: true, empty: "이 안에 반대되는 점을 아무도 찾지 못했습니다 (찾아본 곳: {})", unshown: "반대되는 점", example: "what speaks against it",
    description: "What speaks against the option we recommend: its cost, or when the other one is better; or 'none found in <where one looked>'.", since: 66 },
  { on: ["question"], name: "now", property: "seen", label: "지금까지는", fill: "round", need: "check", option: true, none: "따로 정해 둔 것이 없었습니다", unshown: "지금까지의 방식", example: 1,
    description: "Which option is today's way, by its index, or \"none\"; of a question without options the value until now.", since: 66 },
  { on: ITEMS, name: "by", property: "seen", label: "제안한 이", fill: "round",
    description: "Who proposes: `interview check` and `page` write the model and the session that asks; a key of `people` names a person.", since: 66 },
  // Marks of the round file that the page does not show.
  { on: ["question"], name: "many", property: null, label: null, fill: "round", description: "Several options may hold.", since: 66 },
  { on: ["question"], name: "first", property: null, label: null, fill: "round",
    description: "He answers before he sees the default; unanswered it stays open.", since: 66 },
  { on: ITEMS, name: "asked", property: "asked", type: "string", max: 64, restricted: true, label: null, fill: "round",
    description: "Who decides this item: a key of `people` of the round, or user where the round names nobody. An item for two people is two rows; of an old page on which nobody said who answers, one row that names both.", since: 66 },
  { on: ITEMS, name: "again_of", property: "again_of", type: { ref: "question" }, restricted: "a reference", label: null, fill: "round",
    description: "The question of an earlier round that this one asks again; once he answered this one, that one is replaced. Our default, left alone here, replaces no decision of his.", since: 66 },
  { on: ["criterion"], name: "use_action", property: null, label: null, fill: "round",
    description: "The act that is its use, <store>:<action type>; goes to criterion.use_action.", since: 66 },
  // What came back.
  { on: ["proposal", "criterion"], name: null, property: "default_answer", type: "string", max: 1200, restricted: true, label: null, fill: "program",
    description: DEFAULT, since: 42 },
  { on: ALL, name: null, property: "round", type: "integer", restricted: "a number", label: null, fill: "program",
    description: "The number of the round of the interview it was an item of.", since: 66 },
  { on: ALL, name: null, property: "item_kind", type: { value_type: "question_item_kind" }, restricted: "a word of ours", label: null, fill: "program",
    description: "question, proposal (in unless he takes it out), criterion (agreed unless it feels wrong to him) or whole (his words on the whole round).", since: 66 },
  { on: ALL, name: null, property: "seen", type: list, max: 12000, restricted: true, label: null, fill: "program",
    description: "What stood beside it on the page, one entry '<label>: <value>' for each labelled field without a property of its own.", since: 66 },
  { on: ALL, name: null, property: "choice", type: list, max: 12000, restricted: true, label: null, fill: "answer",
    description: "What holds or was ticked: the texts of the options, the value he gave, or the word of the page; where `pressed` is typed, what a reader took from his words. Empty where nothing was chosen: then `answer`, if there is one, is his own words, and none of the options was taken.", since: 66 },
  { on: ALL, name: null, property: "pressed", type: { value_type: "question_pressed" }, restricted: "a word of ours", label: null, fill: "answer",
    description: "Whether he chose it himself: yes, no (our default stood), not_seen (our default stood and he never had the item on his screen), typed (he pressed nothing: a reader took the answer from his words, see `reading` and `read_by`), or not_known (a page that did not record the press).", since: 66 },
  { on: ALL, name: null, property: "said_by", type: "string", max: 64, restricted: true, label: null, fill: "answer",
    description: "Who filled in the page or typed the answer: a key of `people` of the round, user where the round names nobody, or 'not known' (an old page that did not ask).", since: 66 },
  { on: ALL, name: null, property: "reason", type: "string", max: 24000, restricted: true, label: null, fill: "answer",
    description: "His own words beside it, or the part of his message that answers it, verbatim.", since: 66 },
  { on: ALL, name: null, property: "reading", type: "string", max: 1200, restricted: true, label: null, fill: "reading",
    description: "How his words were understood where they agree with the choice, are the answer themselves or make the question pointless, in one sentence; where they differ, `differs` says it.", since: 66 },
  { on: ALL, name: null, property: "read_by", type: "string", max: 200, restricted: true, label: null, fill: "reading",
    description: "Who read his words that way, and who confirmed it.", since: 66 },
  { on: ALL, name: null, property: "given", type: list, max: 2000, restricted: true, label: null, fill: "program",
    description: "The page, or the message he was sent, and the round file, an entry '<path> sha256:<digest>' each, the file's with ' wording:<digest>', which bars another round under its number; then 'shown: copied' where the page or a message in the session's record holds every text, else 'shown: retold ...'.", since: 66 },
  { on: ALL, name: null, property: "differs", type: "string", max: 1200, restricted: true, label: null, fill: "reading",
    description: "How his tick and his words differ, how two people answered unlike, or which decision of his stood before an answer that he took back. Not empty: nothing is decided, and it is asked again.", since: 66 },
  { on: ALL, name: null, property: "adds", type: { array: { ref: "request" } }, restricted: "references", label: null, fill: "reading",
    description: "The requests that his words opened: an order of its own beside the answer.", since: 66 },
  { on: ALL, name: null, property: "answer", type: "string", max: 1200, restricted: true, label: null, fill: "program",
    description: "The answer given, or the reason the question was withdrawn. For an item of a round its choice as one text, or his own words where he took none of the options, cut to the bound; `choice` and `reason` hold them whole.", since: 42 },
  { on: ALL, name: null, property: "answered_by_request", type: { ref: "request" }, restricted: "a reference", label: null, fill: "program", need: true,
    description: "The user's current verified request that answered (a question to the user). When he answered an item of a round is its said_at.", since: 42 },
];
