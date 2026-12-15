## 형태 v1: corpus 도메인 온톨로지 스키마 (v2)

`into` format은 `design-doc`, 단계는 `자세히`, 말투는 ASD-STE100입니다.

**한 줄 요약.** `corpus` 도메인 스키마 v2는 기존 `propose_release`의 게시 시점 점수 기록과 `release_gate`를 유지하고, 점수가 없는 유일한 서빙 `search_release`에 기준 봉인 점수를 1회만 부착하는 `corpus_steward` 전용 액션 `record_release_eval`을 비파괴적으로 추가합니다.

**문제.**

1. 초기 서빙 `search_release`가 봉인 평가 점수 없이 게시되면 `sealed_documentation`, `sealed_writing`, `sealed_transcript`, `authority_defects`, `eval_digest`가 비어 있습니다.
2. `release_gate`는 부모 릴리스에 존재하는 점수 항목만 비교하므로, 점수가 없는 부모를 둔 후속 후보 릴리스에 비퇴행 게이트가 작동하지 않습니다.
3. 스키마 v1에는 게시된 유일 서빙 릴리스에 기준 봉인 점수를 1회 부착하는 액션이 없습니다.
4. 원인: `propose_release`는 새 후보 생성 시점에만 점수를 기록하며, 이미 서빙 중인 미채점 릴리스의 기준 점수를 부트스트랩하는 단발성 스튜어드 액션이 없습니다.

**전체 구조** (정한 뒤의 모습)

```text
[+] 새로 생김 [~] 다시 만듦 [ ] 그대로

① 코퍼스 인덱스 파일 (Git)            ② corpus 온톨로지 저장소 (/var/lib/ontology-platform/ont/corpus)
[ ] palantir/index/items.jsonl  ──1──▶  [ ] records 소스 publications → publication¹ (소스 소유)
[ ] anthropic/index/items.jsonl         [ ] search_release² / publication_ruling³ / citation⁴ (온톨로지 소유)
                                        [ ] SQL 함수 release_gate⁵ / withdrawn_items⁶ / served_releases⁷
                                        [~] 스키마 version 2 (비파괴, migrations 없음)
                                        [+] 액션 record_release_eval¹¹ (유일 서빙 릴리스 1회 기준 점수 부착)
                                        [~] 액션 7종 + roles.json (corpus_intake⁸ 2종, corpus_steward⁹ 5종)

③ 설치·검증 도구                      ④ 운영 저장소·호출자
[ ] ontology/corpus/install.sh  ──2──▶  [ ] --plan (기존 저장소 대비 v1→v2 비파괴 계획, 쓰기 없음)
                                ──3──▶  [ ] --commit --accepted-by --plan-sha256 (0700 디렉터리, 0600 roles.json)
[~] ontology/corpus/rehearsal.sh ──4──▶ [~] 임시 저장소 v2 검증 (record_release_eval 시나리오·실적용 포함) 후 삭제
[ ] ontology/work.schema.json           [ ] work 저장소(/var/lib/ontology-platform/ont/v2) 및 deploy/roles.json 무변경
```

**part별 판정**

| part | 검토 기준 | 최종 | 한 줄 이유 |
| --- | --- | --- | --- |
| ① 코퍼스 인덱스 파일 | 기존 `cl-items` 계약 유지 | 유지 | 두 `items.jsonl`과 `publication` 소스를 변경하지 않습니다. |
| ② `corpus` 온톨로지 저장소 | 비파괴 진화·단발성 제출 조건·역할 분리 | 수정 | `propose_release`와 `release_gate`를 유지하고 `corpus_steward` 전용 `record_release_eval`을 추가해 version 2로 올립니다. |
| ③ 설치·검증 도구 | v2 버전·권한·제출 조건·게이트 회귀 검증 | 수정 | `install.sh`는 유지하고 `rehearsal.sh`가 7종 액션 권한과 `record_release_eval` 전 경로를 검증합니다. |
| ④ 운영 저장소·호출자 | 범위 격리·병합 후 설치 원칙 | 유지 | `work` 도메인·`deploy/roles.json`·호출자 코드를 건드리지 않고 병합 커밋에서 수동 설치합니다. |

**고른 안과 버린 안**

| 고른 안 | 버린 안 | 이유 |
| --- | --- | --- |
| `propose_release`의 게시 시점 점수 기록을 유지하고, 미채점 유일 서빙 릴리스용 1회 액션 `record_release_eval`을 추가 | 모든 릴리스의 평가 점수를 반복 덮어쓰는 일반 수정 액션 추가 | 반복 수정은 감사 기준선을 흔들며, 1회 부트스트랩 조건(`eval_already_recorded`)으로 불변 기준을 고정합니다. |
| `record_release_eval`을 `search_release`의 기존 5개 점수 속성에 `modify_object`로 기록 | 별도 `release_eval` 객체 타입 신설 및 `release_gate` 재작성 | 기존 `search_release`와 `release_gate` 계약을 깨지 않고 비파괴(v1→v2)로 확장합니다. |
| `not_the_served_release`와 `eval_already_recorded` 두 제출 조건으로 후보·롤백·교체된 릴리스와 재기록을 차단 | 호출자 스크립트에서만 상태와 기존 점수를 검사 | 엔진 제출 조건이 모든 호출 경로에서 잘못된 기록을 일관되게 거부합니다. |
| `record_release_eval` 권한을 `corpus_steward` 역할에만 부여 | `corpus_intake` 또는 무역할 호출자에게 허용 | 기준선 확정 결정은 게시 권한을 가진 `corpus_steward`에 귀속합니다. |
| `publication`, `publication_ruling`, `withdraw_publication`, `restore_publication` 및 `served_releases(except)` 유지 | 기존 객체·액션·함수 이름 변경 또는 `superseded` 상태 도입 | `ci/check-schema-design.py` 0건 기준과 기존 v1 동작을 그대로 유지합니다. |
| `corpus` 전용 저장소 디렉터리(`/var/lib/ontology-platform/ont/corpus`)와 서면 승인 기반 `install.sh` 유지 | `work` 저장소 합승 또는 병합 시 자동 설치 | 공개 코퍼스 보관 경계와 `plan_sha256`¹⁰ 승인 절차를 그대로 지킵니다. |

- **결정 중심 모델링의 근거**: 온톨로지는 단순 데이터가 아니라 데이터·로직·액션·보안 4요소로 의사결정을 표현합니다 (`palantir/docs/foundry/architecture-center/ontology-system.md:13`, `:25-35`).
- **원천 시스템 직복사 금지 및 과업 검증의 근거**: 온톨로지는 소스 시스템의 단순 통과 계층이 아니며 사람과 에이전트의 실제 과업 질문으로 검증해야 합니다 (`palantir/docs/foundry/ontology/ontology-design-validation.md:15-19`).
- **스키마 구조·액션 설계 지침의 근거**: 온톨로지 구조는 운영 워크플로가 요구하는 명확한 객체·속성·액션 경계에 맞춰 최소 변경으로 진화해야 합니다 (`palantir/docs/foundry/ontology/ontology-structural-guidance.md:73-76`).
- **액션 로그 감사의 근거**: 액션 로그는 제출된 액션 결정을 기록해 감사와 후속 의사결정 입력으로 제공합니다 (`palantir/docs/foundry/action-types/action-log.md:11-20`).
- **제출 조건 강제의 근거**: 제출 조건은 액터와 매개변수 객체 상태에 대한 비교 규칙으로 잘못된 결정을 차단하므로, `record_release_eval`의 `not_the_served_release`와 `eval_already_recorded`를 엔진에서 강제합니다 (`palantir/docs/foundry/action-types/submission-criteria.md:30-34`).
- **보관 경계 분리의 근거**: 읽기 보안 정책은 외부 내보내기까지 따라가지 않으므로 공개 코퍼스를 별도 저장소와 산출물로 분리해야 합니다 (`palantir/docs/foundry/object-permissioning/object-security-policies.md:17-19`).
- **청크·벡터 분리의 근거**: 청크는 원래 문서와 연결된 검색 단위이나 현 엔진은 벡터 속성과 10,000건 초과 집계를 지원하지 않으므로 릴리스 인덱스 파일에 남깁니다 (`palantir/docs/foundry/ontology/document-processing.md:33-35`).

**트레이드오프**

- `record_release_eval`은 1회 전용이므로 기준 점수를 잘못 기록한 경우 제자리 수정 대신 새 후보 릴리스를 `propose_release`로 제출하고 게시해야 합니다.
- 같은 OS 계정(`uid:0`) 안의 역할은 커널 격리가 아니라 오류 방지용 선언 검증입니다.
- `publish_release`가 이전 릴리스의 `status`를 바꾸지 않으므로 현재 서빙 릴리스는 `served_releases` 로직으로 계산합니다.
- `record_release_eval`은 다섯 평가 매개변수(`sealed_documentation`, `sealed_writing`, `sealed_transcript`, `authority_defects`, `eval_digest`)를 모두 필수로 요구하므로 부분 채점 부트스트랩은 허용하지 않습니다.

**순서.**

1. 이 PR을 검토하고 `main`에 병합합니다.
2. 병합 커밋에서 `ontology/corpus/install.sh --plan`을 실행해 v1→v2 비파괴 계획(`breaking: false`)과 `plan_sha256`을 확인합니다.
3. 사용자가 `plan_sha256`을 서면으로 승인합니다.
4. `ontology/corpus/install.sh --commit <sha> --accepted-by <request> --plan-sha256 <digest>`로 `/var/lib/ontology-platform/ont/corpus`에 스키마 v2를 설치합니다.
5. `ont --sql-store /var/lib/ontology-platform/ont/corpus describe`, `ont scenario`, `ontology/corpus/rehearsal.sh $(command -v ont)`로 `record_release_eval` 활성과 비파괴 설치를 확인합니다.
6. 현재 유일 서빙 `search_release`에 `record_release_eval`을 1회 적용해 기준 봉인 점수를 기록한 뒤, 후속 후보 릴리스가 `release_gate`를 통과해 게시되는지 확인합니다.

───

¹ `publication`: `publications` 레코드 소스가 `items.jsonl`에서 색인하는 공개 코퍼스 문서·발표 객체. 예: `area: "palantir"`, `class: "documentation"`, `path: "palantir/docs/foundry/architecture-center/ontology-system.md"`.
² `search_release`: 불변 검색 인덱스 릴리스의 후보·게시·롤백 상태를 담는 온톨로지 소유 객체. 예: `status: "candidate"`, `parent`, `replaces`, `sealed_documentation`.
³ `publication_ruling`: 스튜어드가 특정 `publication`을 검색에서 제외하기 위해 열고 복원 시 닫는 판정 객체. 예: `status: "open"`, `reason`, `decided_at`.
⁴ `citation`: 결정이나 문서가 인용한 고정 코퍼스 구절을 기록하는 온톨로지 소유 객체. 예: `pinned: "palantir/docs/...:13-25@aaaaaaaaaaaa"`, `last_verdict: "exact"`.
⁵ `release_gate`: 부모가 없으면 통과하고, 부모가 있으면 부모가 가진 모든 클래스 점수가 하락하지 않고 `authority_defects`가 늘지 않을 때만 참을 돌려주는 SQL 함수. 예: `release_gate(candidate)`.
⁶ `withdrawn_items`: 현재 열린 `publication_ruling`의 `{item, path, ruling, reason}` 목록을 경로 순으로 돌려주는 SQL 함수. 예: `ont fn withdrawn_items`.
⁷ `served_releases`: 다른 `published` 릴리스가 `replaces`로 가리키지 않는 `published` 릴리스 개수를 세는 SQL 함수. 예: `served_releases(except: $replaces)`.
⁸ `corpus_intake`: `propose_release`와 `record_citation`만 허용된 수집·제안 역할. 예: `record_release_eval` 호출 시 `not_granted` 거부.
⁹ `corpus_steward`: `publish_release`, `rollback_release`, `record_release_eval`, `withdraw_publication`, `restore_publication` 5종만 허용된 게시·평가·철회 역할. 예: `propose_release` 호출 시 `not_granted` 거부.
¹⁰ `plan_sha256`: `ont --sql-store DIR schema plan`이 산출하는 계획 JSON의 소문자 64자리 SHA-256 다이제스트. 예: `install.sh --plan-sha256 <digest>`.
¹¹ `record_release_eval`: 점수가 아직 없는 유일한 서빙 `published` `search_release`에 5개 봉인 평가 필드(`sealed_documentation`, `sealed_writing`, `sealed_transcript`, `authority_defects`, `eval_digest`)를 1회만 기록하는 `corpus_steward` 전용 액션. 예: 두 번째 호출 시 `eval_already_recorded` 거부.
