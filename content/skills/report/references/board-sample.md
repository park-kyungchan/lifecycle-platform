# Samples of a report and of an explanation

The values are invented. The samples show most of the form; these are the rules behind them:

- A Hangul letter takes two columns, and a box line, an arrow or a mark takes one. A line inside a fence has at most 80. `python3 -I /root/.agents/skills/report/scripts/width.py < draft.md` finds lines that are too long.
- A board is open on the right. Draw a closed box only with `width.py --box <title>`, which pads each row to its border.
- Use the six marks and no emoji. Put a long path, a URL or a command on its own line outside the fence.
- A diagram runs from top to bottom with `①②③`, and a numbered list with the same numbers explains it.
- Of several options the recommended one comes first, marked `(권장)` (reading: "recommended"). Keep the line `모르는 것` (reading: "what is unknown") whenever a value is estimated or missing.
- The last fence lists the decisions, and one sentence after it says what a bare `기본대로` (reading: "as the defaults") accepts and what happens without an answer.

## A report

```text
┌─ 상황판 ─ 10:30Z ─┐
│ ✔ 설치 확인   ok  │
│ ▶ review   12분   │
└───────────────────┘
```

`content-refit`은 설치까지 끝났고, 다음 단계인 review가 돌고 있습니다. 정하실 것은 host 밖 사본의 방식 하나입니다.

```text
┌─ 상황판 · 10:30Z
│ ✔ 설치 확인      installed = merged (checksum 3개)
│ ▶ unit review    실행 12분째 / 90
│ ? host 밖 사본   방식 선택 대기 ← 결정
└─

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

## An explanation

An explanation goes from the whole to the parts: the big picture with a diagram, the order in which things happen, the problem in plain words, then one card for each decision.

## 1. 큰 그림

`backup-run`은 매일 밤 store를 압축해 Drive로 보내는 명령입니다.

```text
 cron (03:00Z)
   │ backup-run --target drive
   ▼
 ① scripts/backup-run.sh             ← 입력 검사
   ├─ ② sqlite3 .backup              ← 사본 만들기
   ├─ ③ zstd 압축                    ← 크기 줄이기
   │    (사본이 있을 때만)
   └─ ④ rclone copy → drive:backups  ← 밖으로 보내기
```

## 2. 작동 순서

1. ① **입력 검사**: `--target`이 `drive`가 아니면 거절합니다.
2. ② **사본**: `sqlite3 .backup`이 `/var/backups/store.db`를 씁니다.
3. ③ **압축**: 사본이 있을 때만 `zstd`가 `store.db.zst`를 씁니다.
4. ④ **전송**: `rclone copy`가 `drive:backups`에 올립니다.

## 3. 결정

**Q1. 압축하고 보낼까?**

```text
 A안 (권장)  압축 후 전송
   바뀌는 곳  ③ 단계 추가
   좋은 점    전송량 감소 (PROJECTED)
   모르는 것  복원 시간 (미측정)
 B안         원본 그대로 전송
   약한 점    전송량 그대로

 사용량  ███░░░░░░░ 30%  quota-x (MEASURED, ap status, 10:30Z)
```

**Q2. 몇 시에 돌릴까?**

03:00Z는 수업 시간과 겹치지 않습니다(예시).

```text
결정
 ? 1 압축   권장: A (전송량 감소)   대안: B
 ? 2 시각   권장: 03:00Z            대안: 05:00Z
───
¹ rclone: 원격 저장소로 파일을 복사하는 명령 (예: rclone copy a drive:b)
```

'기본대로' = 1~2 모두 권장안. 답이 없으면 읽기만 하고 대기.
