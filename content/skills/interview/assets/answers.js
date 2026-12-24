// The part of an interview page that is the same in every work (skill interview). The design around it is free.
// scripts/interview puts this file and the questions into the page. A design uses only the object Interview:
//   Interview.round                  {id, round, stage, title, whole, basis, counsel, changed, settled, questions, proposals,
//                                    criteria}, as in r<N>.json
//   Interview.get(id)                the present answer: an option's index, a list of indexes (many), or the value of a
//                                    question without options; for a proposal true while it stays in; for a criterion
//                                    true once it is marked as odd; null for a question with "first" until he answers:
//                                    draw such a question without its recommendation as long as it is null
//   Interview.set(id, value)         keeps an answer (also in the browser, where that is allowed)
//   Interview.note(id[, text])       reads or keeps his own words beside an item; the id "all" is the whole page
//   Interview.changed(id)            differs from the default, or has a note
//   Interview.changes()              the ids of all changed items
//   Interview.on(fn)                 calls fn after every change, and once now
//   Interview.text()                 the answer as he pastes it into the pane
//   Interview.copy(field)            copies it; where the browser refuses, shows and selects it in that textarea
//   Interview.saw(id)                he has had the item before his eyes. Elements that carry data-ask="<id>" are watched
//                                    by themselves; call it only for what is drawn on a canvas
//   Interview.open()                 the ids of questions with "first" that he has not answered
//   Interview.missing()              ids that no element of the page carries as data-ask="<id>"; must be empty
const Interview = (round => {
  const items = {};
  for (const [kind, list] of [['question', round.questions], ['proposal', round.proposals], ['criterion', round.criteria]])
    for (const item of list || []) items[item.id] = { kind, item };
  const place = 'interview:' + round.id + ':' + round.round;
  const one = text => String(text).replace(/\s+/g, ' ').trim();
  const name = id => { const { kind, item } = items[id]; return one(kind === 'question' ? item.ask : kind === 'proposal' ? item.name : item.text); };
  // An answer belongs to the wording it was given to: after an update that changes a question, its old answer is dropped.
  const wording = id => JSON.stringify([name(id), items[id].item.options || null, ...(items[id].item.show ? [items[id].item.show] : [])]);
  const byDefault = id => { const { kind, item } = items[id]; return kind === 'question' ? (item.first ? null : item.default) : kind === 'proposal'; };
  const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
  let kept = { answers: {}, notes: {}, seen: {} };
  try { kept = Object.assign(kept, JSON.parse(localStorage.getItem(place) || '{}')); } catch (e) { /* kept in the page only */ }
  const known = id => { if (!items[id]) throw new Error('interview: no item ' + id); };
  const listeners = [];
  const store = () => { try { localStorage.setItem(place, JSON.stringify(kept)); } catch (e) { /* kept in the page only */ } };
  const keep = () => { store(); listeners.forEach(fn => fn()); };
  const api = {
    round,
    get(id) { known(id); const a = kept.answers[id]; return a && a.wording === wording(id) ? a.value : byDefault(id); },
    set(id, value) {
      known(id);
      if (Array.isArray(value) && items[id].item.many) value = [...new Set(value)].sort((a, b) => a - b);
      if (same(value, byDefault(id))) delete kept.answers[id]; else kept.answers[id] = { value, wording: wording(id) };
      keep();
    },
    note(id, text) {
      if (id !== 'all') known(id);
      if (text !== undefined) { if (text.trim()) kept.notes[id] = text; else delete kept.notes[id]; keep(); }
      return kept.notes[id] || '';
    },
    changed(id) { return !same(api.get(id), byDefault(id)) || !!api.note(id); },
    changes() { return Object.keys(items).filter(api.changed); },
    saw(id) { known(id); if (kept.seen[id] !== wording(id)) { kept.seen[id] = wording(id); store(); } },
    unseen() { return Object.keys(items).filter(id => kept.seen[id] !== wording(id) && !api.changed(id)); },
    open() { return Object.keys(items).filter(id => api.get(id) === null); },
    on(fn) { listeners.push(fn); fn(); },
    text() {
      const changes = api.changes(), unseen = api.unseen(), open = api.open();
      const lines = ['[인터뷰 답] ' + round.id + ' 라운드 ' + round.round + ' 판 ' + round.digest,
        '전체 ' + Object.keys(items).length + '개 중 고르거나 덧붙인 것 ' + changes.length + '개. 나머지는 추천대로 두었습니다.'];
      for (const id of changes) {
        const { kind, item } = items[id], value = api.get(id);
        lines.push('#' + id + ' ' + name(id));
        if (kind === 'proposal') lines.push('  → ' + (value ? '넣기' : '빼기'));
        else if (kind === 'criterion') lines.push('  → ' + (value ? '이상함' : '맞음'));
        else if (value === null) lines.push('  → 아직 안 정함');
        else if (item.options) { const picked = [].concat(value); lines.push('  → (' + picked.map(i => i + 1).join(',') + ') ' + (picked.map(i => one(item.options[i])).join(' / ') || '없음')); }
        else lines.push('  → = ' + JSON.stringify(value));
        if (api.note(id)) lines.push('  덧붙임: ' + one(api.note(id)));
      }
      if (api.note('all')) lines.push('#all', '  덧붙임: ' + one(api.note('all')));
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
})(/*ROUND*/);
if (typeof window !== 'undefined') window.Interview = Interview;
