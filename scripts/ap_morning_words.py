"""The words of the morning mail (specs/ap/morning.md R4, R5). One place, and Opus alone writes in it.

render(reading) turns the reading of scripts/ap-morning (its contract is R2) into (subject, text). A part that
is None was not read, and the text says so. No word here may be one that a teacher would have to look up.
"""
LIMIT = 600  # characters of the text, blanks and line ends counted

AREAS = (("lesson", "수업"), ("studio", "동생분 학원"), ("phone", "휴대폰"), ("server", "서버"))

# The open works by their key in the store: what the owner would call them.
WORKS = {
    "ci-loop": "느려진 작업을 서버가 스스로 알아채는 일",
    "corpus-retrieval": "참고 문서를 빨리 찾게 하는 일",
    "edu-counsel-app-link": "상담 기록을 학원 프로그램에도 넣는 일",
    "edu-decision-evidence": "문항을 고른 근거를 남기는 일",
    "edu-exam-lms-write": "고르신 월말평가를 학원 서버에 올리는 일",
    "edu-grade-authority": "직접 매기신 최종 점수를 기억하는 일",
    "edu-item-cache-pgvector": "모아 둔 문항 자료를 새로 정리하는 일",
    "edu-lesson-screen": "화면만으로 수업을 끝내는 일",
    "edu-paper-identity": "시험지를 번호로 정확히 찾는 일",
    "edu-server-result-entry": "시험 결과를 학원 서버에 적어 넣는 일",
    "edu-skill-pattern-refit": "수업 때 되풀이하시는 말씀을 미리 반영하는 일",
    "edu-studyreport-create": "학습 리포트를 저장하고 보내는 일",
    "host-security-hardening": "서버와 PC의 보안을 점검하는 일",
    "host-user-cleanup": "PC의 임시 설정과 MYBOX의 옛 폴더를 지우는 일",
    "lc-observatory-3d": "서버 상황을 한눈에 보는 화면",
    "lc-one-work-form": "작업 폴더의 모양을 하나로 맞추는 일",
    "lc-ontology-v2": "할 일과 결정을 서버 한곳에 모으는 일",
    "lc-opus56-brain": "서버의 일 전체를 이끄는 일",
    "lc-recovery-and-alerts": "서버가 멈추면 알리고 되살리는 일",
    "lc-thin-loop": "고친 것을 짧은 길로 설치하는 일",
    "palantir-road": "서버를 Palantir 방식으로 바꾸는 일",
    "phone-backend-arch-v2": "휴대폰을 안전하게 다루는 일",
    "studio-music-art": "동생분 학원 앱",
    "ws-agentic-refactor": "덧대어 만든 프로그램을 정리하는 일",
    "ws-tiered-harness": "AI에게 맞지 않는 규칙을 덜어 내는 일",
}

# Questions and reminders that stand in the store in English: what to say, and the line he types.
QUESTIONS = {
    "first-mail": ("이 메일이 보이면, 아무 에이전트에게나 이렇게 써 주십시오.", "메일 봤어"),
    "q-owner-fd-credential-rotation-remind-20261217":
        ("구글 드라이브 연결 열쇠를 새것으로 바꿔야 하는데, 본인 로그인이 필요합니다. 시간이 되실 때 이렇게 써 주시면 차례로 안내합니다.",
         "열쇠 교체 시작"),
    "q-owner-math-theory-corpus-remind-20261223":
        ("멈춰 둔 수학교육 이론 정리를 다시 할까요? 답이 없으면 멈춘 채로 둡니다. 다시 하려면 이렇게 써 주십시오.", "이론 정리 계속"),
    "q-owner-cloud-zero-cost-remind-20261227":
        ("크레딧이 끝난 뒤에 요금이 나갈 수 있는 구멍은 아직 다 막지 못했습니다.", ""),
    "q-owner-print-backup-key-20261230":
        ("백업을 여는 열쇠를 종이에 인쇄해 두셔야 합니다. 시간 되실 때 이렇게 써 주십시오.", "열쇠 인쇄 준비해"),
}

# Where the trouble is, by the program that found it: one program finds many kinds, so the name says the place and
# never what happened there. One that is not here is called unknown.
TROUBLES = {
    "watch:login": "서버 로그인 설정", "watch:delivery": "고친 것을 설치하는 일", "watch:services": "정해진 시간에 하는 일",
    "watch:host": "서버 상태", "watch:records": "기록 사본", "watch:accounts": "AI 계정 로그인", "watch:runtimes": "AI 프로그램",
    "watch:checks": "프로그램 검사", "watch:ci": "프로그램 검사", "watch:drift": "서버 설정", "watch:storage": "자료 보관",
    "watch:transcripts": "비밀번호 노출 점검", "watch:triage": "비밀번호 노출 점검", "watch:compliance": "AI 사용 규칙",
    "watch:holds": "오래 멈춰 둔 일", "watch:bypass-audit": "변경 검사 규칙",
    "break_glass": "급하게 넣은 변경", "ap-check": "프로그램 검사", "ap-routing": "AI에게 일을 나누는 규칙",
}
UNKNOWN = "종류를 모르는 문제"

COPIES = {
    "ont-backup": "할 일 목록", "ont-backup-academy": "수업 기록", "ap-pg-dump": "저장소 전체",
    "ap-live-copy": "작업 폴더", "ap-private-copy": "수업 파일",
}


def trouble_name(detector):
    return TROUBLES.get(detector) or ("에이전트가 찾은 문제" if detector.startswith("lead") else UNKNOWN)


def _date(day):
    return f"{int(day[5:7])}월 {int(day[8:10])}일"


def _names(units):
    return ", ".join(COPIES[u] for u in units)


def _ask(r):
    if all(r.get(k) is None for k in ("ask", "left", "trouble")):
        return 1, [(0, "서버에 적어 둔 할 일 목록이 열리지 않습니다. 아무 에이전트에게나 이렇게 써 주십시오."), (0, "→ 할 일 목록 고쳐")]
    a = r.get("ask")
    if a is None:
        return "못 읽음", [(0, "여쭐 것이 있는지 오늘은 읽지 못했습니다.")]
    if not a["waiting"]:
        return 0, [(0, "없습니다.")]
    say, reply = QUESTIONS.get(a.get("key")) or (a.get("say"), a.get("reply"))
    if not say:
        return 1, [(0, f"답을 기다리는 질문이 {a['waiting']}개 있습니다. 이렇게 쓰시면 에이전트가 쉬운 말로 여쭙니다."), (0, "→ 질문 보여줘")]
    more = [(3, f"답을 기다리는 질문이 {a['waiting'] - 1}개 더 있습니다.")] if a["waiting"] > 1 else []
    return 1, [(0, say), (0, f"→ {reply}")] + more


def _told(texts):
    """At most two of the Lead's own sentences, and the number of the others."""
    say = [t for t in texts if t][:2]
    rest = len(texts) - len(say)
    return [(1, t) for t in say] + ([(1, f"그 밖에 {rest}가지는 에이전트에게 물어보시면 됩니다.")] if rest else [])


def _new(r, span):
    out = _told(r["new"]) if r.get("new") else []
    if r.get("new") is None:
        out.append((0, "오늘은 읽지 못했습니다."))
    elif not out:
        out.append((0, "확인된 것은 없습니다."))
    landed = r.get("landed")
    if landed is None and r.get("new") is not None:
        out.append((0, "고쳐서 설치한 것이 있는지는 읽지 못했습니다."))
    if landed:
        fixed = [f"{name} {landed[a][0]}건" for a, name in AREAS if landed.get(a, [0, 0])[0]]
        loose = [f"{name} {landed[a][1]}건" for a, name in AREAS if landed.get(a, [0, 0])[1]]
        if fixed:
            out.append((2, f"{span} 고쳐서 설치한 것: {', '.join(fixed)}."))
        if loose:
            out.append((3, f"고쳤지만 설치됐는지는 기록이 없어 모르는 것: {', '.join(loose)}."))
    return out


def _fresh(r):
    """What is new and wrong, for subject and text alike. A failed copy or a told mistake may stand among the counted
    rows too, so nothing is added up: a number stands only where the rows are all there is."""
    t, c = r.get("trouble"), r.get("copies")
    if (c and c["bad"]) or (t and t["told"]):
        return "있음"
    if t is None or (not t["new"] and (c is None or c["unknown"] or r.get("watched", True) is None)):
        return "못 읽음"
    return t["new"]


def _trouble(r, span):
    out, t, c = [], r.get("trouble"), r.get("copies")
    if c is None:
        out.append((0, "밤사이 사본을 떴는지 읽지 못했습니다."))
    elif c["bad"]:
        out.append((0, f"자료 사본 뜨기가 실패했습니다: {_names(c['bad'])}."))
    if c and c["unknown"]:
        out.append((0, f"사본을 떴다는 기록이 없는 것: {_names(c['unknown'])}."))
    if t is None:
        out.append((0, "다른 문제가 있었는지는 읽지 못했습니다."))
    else:
        out += _told(t["told"])
        if t.get("login"):
            out.append((0, "서버 로그인 설정이 바뀌었거나, 그대로인지 확인하지 못했습니다." if t["login"] == "live" else
                        "서버 로그인 설정이 한때 바뀌었거나 확인되지 않았습니다. 지금은 끝난 일로 적혀 있습니다."))
        blind = r.get("watched", True) is None
        if blind:
            out.append((0, "문제를 살피는 프로그램이 멈춰 있어, 적히지 않은 문제가 있을 수 있습니다."))
        if t["new"]:
            fixed = f"{t['fixed']}건 고침" if t["fixed"] else "고친 것 없음"
            out.append((0, f"{span} 새 문제 {t['new']}건({fixed}), 못 고친 문제 모두 {t['open']}건."))
            sums = {}
            for detector, n in t["kinds"]:
                sums[trouble_name(detector)] = sums.get(trouble_name(detector), 0) + n
            top = sorted(sums.items(), key=lambda kv: -kv[1])[:3]
            if top:
                out.append((3, "많은 것부터: " + ", ".join(f"{name} {n}건" for name, n in top) + "."))
        else:
            none = [] if blind else [f"{'그 밖에 ' if out else ''}{span} 새로 생긴 문제는 없습니다."]
            if none or t["open"]:
                out.append((0, " ".join(none + ([f"전부터 못 고친 문제는 {t['open']}건입니다."] if t["open"] else []))))
    if c and not c["bad"] and not c["unknown"]:
        out.append((1, "자료 사본은 모두 떠 두었습니다."))
    return out


def _left(r, span):
    left = r.get("left")
    if left is None:
        return [(0, "오늘은 세지 못했습니다.")]
    if not left["total"]:
        return [(0, "맡기신 일을 모두 마쳤습니다.")]
    parts = ", ".join(f"{name} {left['areas'][a]}" for a, name in AREAS if left["areas"].get(a))
    ended = [f"{word} 일 {left[k]}가지" for k, word in (("done", "끝낸"), ("dropped", "그만둔")) if left[k]]
    out = [(0, f"맡기신 일 {left['total']}가지({parts}). {span} {', '.join(ended) or '끝낸 일은 없습니다'}.")]
    old = left.get("oldest")
    if old:
        name = WORKS.get(old["key"], "아직 쉬운 이름을 붙이지 않은 일")
        out.append((1, f"가장 오래된 것: {name}({_date(old['since'])}부터)."))
    return out


def _use(r):
    u = r.get("usage")
    if not u:
        return []
    before = f", 그 전날 {u['before']}%" if u.get("before") is not None else ""
    return [(2, f"Claude 사용: 지난 하루 일주일 한도의 {u['pct']}%{before}.")]


def _enough(c):
    """Whether the credit carries what runs every day until it ends, and how much new paid work may still use."""
    if c.get("spare") is None:
        return []
    carries = (f"매일 나가는 고정비를 끝나는 날까지 빼도 {c['spare']:,}원이 남습니다" if c["spare"] >= 0
               else f"매일 나가는 고정비만으로도 {-c['spare']:,}원이 모자랍니다")
    stop = f"새로 쓰는 유료 작업은 {c['to_stop']:,}원 뒤에 자동으로 멈춥니다" if c["to_stop"] > 0 else "새로 쓰는 유료 작업은 이미 멈췄습니다"
    return [(1, f"- {carries}. {stop}.")]


def _always(r):
    a, c = r.get("always"), r.get("cost")
    out = [(0, "- 구글 클라우드 요금은 오늘 읽지 못했습니다.")] if c is None else [
        (1, f"- 구글 클라우드: 크레딧 말고 더 낸 돈 {c['beyond']:,}원, 남은 크레딧 약 {c['left'] // 10000}만 원({_date(c['until'])}까지).")] + _enough(c)
    if a is None:
        return out + [(0, "- 다른 알림은 오늘 읽지 못했습니다.")]
    says = [" → ".join(filter(None, QUESTIONS[x["key"]])) if x["key"] in QUESTIONS else x.get("say") for x in a]
    plain, bare = [s for s in says if s], sum(not s for s in says)
    return out + [(1, f"- {s}") for s in plain] + ([(1, f"- 쉬운 말로 옮기지 못한 알림 {bare}가지")] if bare else [])


def render(r):
    span = "지난 하루" if r["hours"] <= 36 else f"지난 {round(r['hours'] / 24)}일 동안"
    todo, ask = _ask(r)
    parts = [("하실 일", ask), ("새로 쓰실 수 있는 것", _new(r, span)), ("잘못된 것", _trouble(r, span)),
             ("남은 일", _left(r, span) + _use(r)), ("계속 알려 달라고 하신 것", _always(r))]
    cut = 0
    while True:
        text = "\n\n".join("■ " + head + "\n" + "\n".join(x for _, x in lines) for head, lines in parts if lines)
        text += f"\n\n길어서 {cut}줄을 뺐습니다." if cut else ""
        worst = max(p for _, lines in parts for p, _ in lines)
        if len(text) <= LIMIT or worst == 0:
            break
        lines = [lines for _, lines in parts if any(p == worst for p, _ in lines)][-1]
        del lines[max(i for i, (p, _) in enumerate(lines) if p == worst)]
        cut += 1
    left = r.get("left")
    return f"하실 일 {todo} · 새 문제 {_fresh(r)} · 남은 일 {left['total'] if left else '못 읽음'}", text
