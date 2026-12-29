# A sample of a report

The values are invented. The rules behind the sample:

- A Hangul letter takes two columns, and a box line, an arrow or a mark takes one. A line inside a fence has at most 80. `python3 -I /root/.agents/skills/report/scripts/width.py < draft.md` finds lines that are too long.
- A board is open on the right. Draw a closed box only with `width.py --box <title>`, which pads each row to its border.
- Use the six marks and no emoji. Put a long path, a URL or a command on its own line outside the fence.
- Of several options the recommended one comes first, marked `(권장)` (reading: "recommended").
- One sentence after the decisions says what a bare `기본대로` (reading: "as the defaults") accepts and what happens without an answer.
- An explanation goes from the whole to the parts: a diagram from top to bottom with `①②③`, then a numbered list with the same numbers.

## The sample

`content-refit`은 설치까지 끝났고, 다음 단계인 review가 돌고 있습니다. 정하실 것은 host 밖 사본의 방식 하나입니다.

```text
┌─ 상황판 · 10:30Z
│ ✔ 설치 확인      installed = merged (checksum 3개)
│ ▶ unit review    실행 12분째 / 90
│ ? host 밖 사본   방식 선택 대기 ← 결정
└─

결정
 ? host 밖 사본   (권장) private GitHub repo: 기존 방식과 같음
                  대안: 다른 저장소 복사

미확인
 복원 시간은 재지 않았습니다. 첫 복원 시험에서 잽니다.
```

'기본대로' = private GitHub repo. 답이 없으면 사본 없이 기다리고, 나머지 작업은 계속합니다.
