# Report sample (invented values)

Every part of the form of the report skill, as a terminal shows it: Hangul takes two columns, box-drawing, arrows and marks one, so every line of the box has the same display width and no line inside the text block passes 80 columns.

```text
pull request 하나와 review 하나에 대한 보고입니다.
┌─ 상황판 ────────────────────────────────── 10:30Z ─┐
│ ✔ 설치 확인      installed = merged (checksum 3개) │
│ ▶ unit review    실행 12분째 / 90                  │
│ ? host 밖 사본   방식 선택 대기 ← 결정             │
└────────────────────────────────────────────────────┘

연결
 ✔ intent ctx-refit
 └─ ✔ unit content-refit       ← intent
    └─ ▶ review                ← unit
       └─ ? merge (PR #530)    ← review accept
          └─ · deploy          ← merge

Q  빠진 평가 대상이 있나?
A  있음: blocking¹ 5건. 모두 intent의 criteria에 넣음.
   → 근거  ap status <intent key> (10:15Z)
   → 다음  reviewer가 각 건을 유지·변경·제거로 판정

결정
 ? host 밖 사본   권장: private GitHub repo (기존 방식과 같음)
                  대안: 다른 저장소 복사
───
¹ blocking: 고치지 않으면 다음 단계로 갈 수 없는 지적
```
