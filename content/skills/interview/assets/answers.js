// The part of an interview page that is the same in every work (skill interview). The design around it is free.
// scripts/interview puts this file, the questions and the table of the fields (fields.json, built from
// ontology/contract/question.ts) into the page. A design uses only the object Interview:
//   Interview.round                  {id, round, stage, title, whole, basis, counsel, changed, settled, people, questions,
//                                    proposals, criteria}, as in r<N>.json
//   Interview.parts(id)              what he has to see beside the item, in order: [{name, label, value, text}], one for each
//                                    field that has a label. Draw them all in a loop, so that a new field needs no new design;
//                                    only `options`, with the text of `shows` that belongs to each, is better drawn as what he
//                                    presses. The recommendation of a question with "first", and what we say for and against
//                                    it, are missing until he has answered
//   Interview.title(id)              the question, the name of the proposal or the claim
//   Interview.get(id)                the present answer: an option's index, a list of indexes (many), or the value of a
//                                    question without options; for a proposal true while it stays in; for a criterion
//                                    true once it is marked as odd; null for a question with "first" until he answers
//   Interview.set(id, value)         he chose this: call it for an act of his alone, never while drawing, because the press
//                                    itself is kept, also when he presses the recommendation. null takes his choice back
//   Interview.none(id[, true])       true: he takes none of what you offer, and his words beside the item are the answer. Offer it with
//                                    every item that has options, and lead him to the field for his words; `get` is null then, `set`
//                                    takes it back, and until he has written something the item stands in `open`
//   Interview.pressed(id)            whether he chose it himself; show the recommendation and his choice as two things
//   Interview.note(id[, text])       reads or keeps his own words beside an item; the id "all" is the whole page
//   Interview.changed(id)            he chose it or wrote beside it
//   Interview.changes()              the ids of all changed items
//   Interview.on(fn)                 calls fn after every change, and once now
//   Interview.text()                 the answer as he pastes it into the pane
//   Interview.copy(field)            copies it; where the browser refuses, shows and selects it in that textarea
//   Interview.saw(id)                he has had the item before his eyes. Elements that carry data-ask="<id>" are watched
//                                    by themselves; call it only for what is drawn on a canvas
//   Interview.open()                 the ids of questions with "first" that he has not answered, and of items where he took none of the
//                                    options and has not written his own answer yet
//   Interview.missing()              ids that no element of the page carries as data-ask="<id>"; must be empty
//   Interview.people()               {key: words on the page} when more than one person answers this round, else null. Then ask
//                                    once who is answering, before the first question
//   Interview.who([key])             who is answering, or null; each person's answers are kept apart
//   Interview.asks(id)               whether this item is asked of the one who is answering; hide the others
const Interview = ((round, fields) => {
  const items = {};
  for (const [kind, list] of [['question', round.questions], ['proposal', round.proposals], ['criterion', round.criteria]])
    for (const item of list || []) items[item.id] = { kind, item };
  const people = round.people && Object.keys(round.people).length > 1 ? round.people : null;
  const place = 'interview:' + round.id + ':' + round.round;
  const one = text => String(text).replace(/\s+/g, ' ').trim();
  const his = text => text.split('\n').map(one).join(' ⏎ ').trim();  // his own line breaks: a terminal may break lines too
  const held = value => value !== undefined && value !== null && value !== '';
  const name = id => { const { kind, item } = items[id]; return one(kind === 'question' ? item.ask : kind === 'proposal' ? item.name : item.text); };
  const shown = id => fields.filter(f => f.label && f.name && f.on.includes(items[id].kind) && held(items[id].item[f.name]));
  // An answer belongs to the wording it was given to: after an update that changes anything he saw there, his old answer is dropped.
  const wording = id => JSON.stringify([name(id), ...shown(id).map(f => [f.name, items[id].item[f.name]])]);
  const byDefault = id => { const { kind, item } = items[id]; return kind === 'question' ? (item.first ? null : item.default) : kind === 'proposal'; };
  const words = (id, value) => {
    const { kind, item } = items[id];
    if (kind === 'proposal') return value ? '넣기' : '빼기';
    if (kind === 'criterion') return value ? '이상함' : '맞음';
    if (!item.options) return '= ' + JSON.stringify(value);
    const picked = [].concat(value);
    return '(' + picked.map(i => i + 1).join(',') + ') ' + (picked.map(i => one(item.options[i])).join(' / ') || '없음');
  };
  const plain = (id, field) => {
    const { item } = items[id], value = item[field.name];
    if (field.none && value === 'none') return field.none;
    if (field.option) return item.options ? [].concat(value).map(i => one(item.options[i])).join(' / ') || '없음' : typeof value === 'string' ? value : JSON.stringify(value);
    return Array.isArray(value) ? value.map(one).join(' / ') : typeof value === 'object' ? JSON.stringify(value) : String(value);
  };
  const empty = () => ({ answers: {}, notes: {}, seen: {} });
  const load = key => { try { return JSON.parse(localStorage.getItem(key) || 'null'); } catch (e) { return null; /* kept in the page only */ } };
  const save = (key, value) => { try { localStorage.setItem(key, JSON.stringify(value)); } catch (e) { /* kept in the page only */ } };
  const memory = {};  // each person's answers, also where the browser keeps nothing
  let who = people ? load(place + '#who') : null;
  if (!people || !(who in people)) who = null;
  const shelf = () => who ? place + ':' + who : place;
  const fetched = () => memory[shelf()] || (memory[shelf()] = Object.assign(empty(), load(shelf())));
  let kept = fetched();
  const known = id => { if (!items[id]) throw new Error('interview: no item ' + id); };
  const listeners = [];
  const store = () => save(shelf(), kept);
  const keep = () => { store(); listeners.forEach(fn => fn()); };
  const mine = () => Object.keys(items).filter(id => api.asks(id));
  const api = {
    round,
    title(id) { known(id); return name(id); },
    parts(id) {
      known(id);
      // The recommendation and what we say for and against it lean him: a question with "first" shows none of it before his answer.
      return shown(id).filter(f => !f.leans || byDefault(id) !== null || api.get(id) !== null)
        .map(f => ({ name: f.name, label: f.label, value: items[id].item[f.name], text: plain(id, f) }));
    },
    get(id) { known(id); return api.none(id) ? null : api.pressed(id) ? kept.answers[id].value : byDefault(id); },
    none(id, yes) {
      known(id);
      if (yes) { kept.answers[id] = { none: true, wording: wording(id) }; keep(); }
      return api.pressed(id) && !!kept.answers[id].none;
    },
    pressed(id) { known(id); const a = kept.answers[id]; return !!a && a.wording === wording(id); },
    set(id, value) {
      known(id);
      if (Array.isArray(value) && items[id].item.many) value = [...new Set(value)].sort((a, b) => a - b);
      if (value === null || value === undefined) delete kept.answers[id]; else kept.answers[id] = { value, wording: wording(id) };
      keep();
    },
    note(id, text) {
      if (id !== 'all') known(id);
      if (text !== undefined) { if (text.trim()) kept.notes[id] = text; else delete kept.notes[id]; keep(); }
      return kept.notes[id] || '';
    },
    changed(id) { return api.pressed(id) || !!api.note(id); },
    changes() { return mine().filter(api.changed); },
    saw(id) { known(id); if (kept.seen[id] !== wording(id)) { kept.seen[id] = wording(id); store(); } },
    unseen() { return mine().filter(id => kept.seen[id] !== wording(id) && !api.changed(id)); },
    open() { return mine().filter(id => api.get(id) === null && !(api.none(id) && api.note(id))); },
    people() { return people; },
    who(key) {
      if (key !== undefined) {
        if (!people || !(key in people)) throw new Error('interview: nobody ' + key);
        const before = kept, unnamed = who === null;
        who = key;
        save(place + '#who', who);
        kept = fetched();
        // What was pressed before the page knew who it was belongs to the one who then says so.
        if (unnamed && !Object.keys(kept.answers).length && !Object.keys(kept.notes).length) {
          Object.assign(kept, before);
          memory[place] = empty();
          save(place, memory[place]);
        }
        keep();
      }
      return who;
    },
    asks(id) { known(id); const asked = items[id].item.asked; return !people || !who || !asked || [].concat(asked).includes(who); },
    on(fn) { listeners.push(fn); fn(); },
    text() {
      const changes = api.changes(), unseen = api.unseen(), open = api.open();
      // "누르거나" says that this page keeps the press; the pages before it wrote "고르거나" (scripts/interview, parse).
      const lines = ['[인터뷰 답] ' + round.id + ' 라운드 ' + round.round + ' 판 ' + round.digest,
        '전체 ' + mine().length + '개 중 누르거나 덧붙인 것 ' + changes.length + '개. 나머지는 추천대로 두었습니다.'];
      if (who) lines.push('[답한 사람] ' + who);
      for (const id of changes) {
        lines.push('#' + id + ' ' + name(id));
        lines.push('  → ' + (api.none(id) ? '이 중에 없음, 제 말이 답입니다' : api.pressed(id) ? words(id, api.get(id)) : byDefault(id) === null ? '아직 안 정함' : '안 누름, 추천은 ' + words(id, byDefault(id))));
        if (api.note(id)) lines.push('  덧붙임: ' + his(api.note(id)));
      }
      if (api.note('all')) lines.push('#all', '  덧붙임: ' + his(api.note('all')));
      if (open.length) lines.push('[꼭 답할 것 중 남음] ' + open.join(' '));
      if (unseen.length) lines.push('[화면에서 보지 않음] ' + unseen.join(' '));
      return lines.concat('[답 끝]').join('\n');
    },
    async copy(field) {
      const text = api.text();
      try { await navigator.clipboard.writeText(text); return true; } catch (e) { /* the field instead */ }
      if (field) { field.hidden = false; field.value = text; field.focus(); field.select(); }
      return false;
    },
    missing() { return Object.keys(items).filter(id => ![...document.querySelectorAll('[data-ask]')].some(n => n.dataset.ask === id)); },
  };
  if (typeof IntersectionObserver === 'function') {
    const eye = new IntersectionObserver(entries => entries.forEach(e => {
      if (e.isIntersecting && (e.intersectionRatio >= 0.5 || e.intersectionRect.height >= innerHeight / 2) && items[e.target.dataset.ask]) { api.saw(e.target.dataset.ask); eye.unobserve(e.target); }
    }), { threshold: [0, 0.25, 0.5] });
    const watched = new WeakSet();
    const look = () => document.querySelectorAll('[data-ask]').forEach(n => { if (!watched.has(n)) { watched.add(n); eye.observe(n); } });
    new MutationObserver(look).observe(document.documentElement, { childList: true, subtree: true, attributes: true, attributeFilter: ['data-ask'] });
    look();
  }
  return api;
})(/*ROUND*/, /*FIELDS*/);
if (typeof window !== 'undefined') window.Interview = Interview;
