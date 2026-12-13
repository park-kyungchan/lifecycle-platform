## 형태 v1: corpus 도메인 온톨로지 스키마

`into` format은 `design-doc`, 단계는 `자세히`, 말투는 ASD-STE100입니다.

**한 줄 요약.** 공개 코퍼스의 릴리스 게시·롤백, 문서 철회·복원, 인용 기록 결정을 `work` 도메인과 분리된 별도 온톨로지 도메인 `corpus`로 고정합니다.

**문제.**

1. 코퍼스 인덱스 파일(`/var/lib/agent-platform/corpus-vectors.sqlite`)이 제자리에서 덮어씌워집니다.
2. 어떤 코퍼스 커밋과 평가 점수로 릴리스를 게시했는지 기록하는 액션 로그가 없습니다.
3. 철회된 문서나 근거 인용을 역할별 권한으로 통제하는 온톨로지 액션이 없습니다.
4. 원인: 코퍼스 운영 결정을 담당하는 독립 도메인 스키마와 별도 저장소 디렉터리가 존재하지 않습니다.

**전체 구조** (정한 뒤의 모습)

```text
[+] 새로 생김 [~] 다시 만듦 [ ] 그대로

① 코퍼스 인덱스 파일 (Git)            ② corpus 온톨로지 저장소 (/var/lib/ontology-platform/ont/corpus)
[ ] palantir/index/items.jsonl  ──1──▶  [+] records 소스 publications → publication¹ (소스 소유)
[ ] anthropic/index/items.jsonl         [+] search_release² / publication_ruling³ / citation⁴ (온톨로지 소유)
                                        [+] SQL 함수 release_gate⁵ / withdrawn_items⁶ / served_releases⁷
                                        [+] 액션 6종 + roles.json (corpus_intake⁸, corpus_steward⁹)

③ 설치·검증 도구                      ④ 운영 저장소·호출자
[+] ontology/corpus/install.sh  ──2──▶  [+] --plan (빈 임시 디렉터리 계획, 쓰기 없음)
                                ──3──▶  [+] --commit --accepted-by --plan-sha256 (0700 디렉터리, 0600 roles.json)
[+] ontology/corpus/rehearsal.sh ──4──▶ [+] 임시 저장소 7건 검증 후 삭제
[ ] ontology/work.schema.json           [ ] work 저장소(/var/lib/ontology-platform/ont/v2) 및 deploy/roles.json 무변경
```

**part별 판정**

| part | 검토 기준 | 최종 | 한 줄 이유 |
| --- | --- | --- | --- |
| ① 코퍼스 인덱스 파일 | 기존 `cl-items` 계약 유지 | 유지 | 두 `items.jsonl`을 절대 경로로 읽으며 기존 생성기를 바꾸지 않습니다. |
| ② `corpus` 온톨로지 저장소 | 결정 4요소·보관 경계·이름 규칙 | 신설 | 데이터·로직·액션·권한을 `work`와 분리된 저장소에서 강제합니다. |
| ③ 설치·검증 도구 | 계획 다이제스트 대조·무오염 | 신설 | `plan_sha256`¹⁰ 불일치 시 쓰기 전에 종료 코드 2로 중단합니다. |
| ④ 운영 저장소·호출자 | 범위 격리·후속 유닛 분리 | 유지 | `work` 도메인과 `deploy/roles.json`을 건드리지 않고 호출자는 `cl-ont-release`에 맡깁니다. |

**고른 안과 버린 안**

| 고른 안 | 버린 안 | 이유 |
| --- | --- | --- |
| `publication`, `publication_ruling`, `withdraw_publication`, `restore_publication` 이름 사용 | 설계 2.5의 `source_item`, `item_ruling`, `withdraw_item`, `restore_item` | `ci/check-schema-design.py`의 `vague_name` 규칙이 끝 단어 `item`을 금지합니다. |
| `served_releases(except)` SQL 함수로 단일 서빙 릴리스 강제, 교체된 릴리스 상태 유지 | `publish_release`가 이전 릴리스를 `superseded`로 수정 | 엔진에 단일 상태 제약이 없고, 서빙 릴리스는 교체되지 않은 `published` 행으로 도출합니다. |
| `corpus` 전용 저장소 디렉터리(`/var/lib/ontology-platform/ont/corpus`) 분리 | `work` 저장소에 도메인 합승 | 공개 코퍼스와 보호 대상 업무 데이터의 보관 경계를 저장소 단위로 분리합니다. |
| 문서·결정만 온톨로지 객체로 모델링 | 청크 객체·벡터 속성·뷰·`demote` 판정·`recheck_citation`·`tools/cite.py` 프로그램 함수 포함 | 엔진에 벡터 속성이 없고 10,000건 읽기 상한이 있으며, 첫 버전에 필요한 최소 결정 6종만 고정합니다. |
| `install.sh --plan` 다이제스트 서면 승인 후 커밋 기반 수동 설치 | 병합·`ap deliver`·`./check` 자동 설치 및 `./check test` 안 시나리오 편입 | 스키마 설치는 사용자의 서면 승인과 승인된 `plan_sha256` 대조를 거쳐야 합니다. |
| 단일 OS 계정 내 `roles.json` 역할 검증(`corpus_intake`, `corpus_steward`) | 이 유닛에서 두 번째 OS 계정 신설 | OS 신원 분리는 `agent-identity-scoping`의 범위이며, 여기서는 역할 거부와 로그 기록을 강제합니다. |

- **결정 중심 모델링의 근거**: 온톨로지는 단순 데이터가 아니라 데이터·로직·액션·보안 4요소로 의사결정을 표현합니다 (`palantir/docs/foundry/architecture-center/ontology-system.md:13`, `:25-35`).
- **원천 시스템 직복사 금지 및 과업 검증의 근거**: 온톨로지는 소스 시스템의 단순 통과 계층이 아니며 사람과 에이전트의 실제 과업 질문으로 검증해야 합니다 (`palantir/docs/foundry/ontology/ontology-design-validation.md:15-19`).
- **액션 로그 감사의 근거**: 액션 로그는 제출된 액션 결정을 기록해 감사와 후속 의사결정 입력으로 제공합니다 (`palantir/docs/foundry/action-types/action-log.md:11-20`).
- **제출 조건 강제의 근거**: 제출 조건은 액터와 매개변수 객체 상태에 대한 비교 규칙으로 잘못된 결정을 차단합니다 (`palantir/docs/foundry/action-types/submission-criteria.md:30-34`).
- **보관 경계 분리의 근거**: 읽기 보안 정책은 외부 내보내기까지 따라가지 않으므로 공개 코퍼스를 별도 저장소와 산출물로 분리해야 합니다 (`palantir/docs/foundry/object-permissioning/object-security-policies.md:17-19`).
- **청크·벡터 분리의 근거**: 청크는 원래 문서와 연결된 검색 단위이나 현 엔진은 벡터 속성과 10,000건 초과 집계를 지원하지 않으므로 릴리스 인덱스 파일에 남깁니다 (`palantir/docs/foundry/ontology/document-processing.md:33-35`).

**트레이드오프**

- 같은 OS 계정(`uid:0`) 안의 역할은 커널 격리가 아니라 오류 방지용 선언 검증입니다.
- `publish_release`가 이전 릴리스의 `status`를 바꾸지 않으므로 현재 서빙 릴리스는 `served_releases` 로직으로 계산합니다.
- `demote` 판정, `recheck_citation`, `tools/cite.py` 프로그램 함수, 뷰, 액션 호출자(`cl-ont-release`)는 첫 버전에 포함하지 않습니다.
- `publication` 소스는 `items.jsonl`이 설치되기 전까지 0건으로 유지됩니다.

**순서.**

1. 이 PR을 검토하고 `main`에 병합합니다.
2. 병합 커밋에서 `ontology/corpus/install.sh --plan`을 실행해 계획과 `plan_sha256`을 사용자에게 제시합니다.
3. 사용자가 `plan_sha256`을 서면으로 승인합니다.
4. `ontology/corpus/install.sh --commit <sha> --accepted-by <request> --plan-sha256 <digest>`로 `/var/lib/ontology-platform/ont/corpus`를 설치합니다.
5. `ontology/corpus/rehearsal.sh $(command -v ont)`를 실행하고, 설치된 저장소의 `ont log`에서 `corpus_intake`의 거부된 `publish_release` 기록을 확인합니다.
6. 후속 유닛 `cl-ont-release`를 연결하고 실제 운영 질문으로 드릴을 수행합니다.

───

¹ `publication`: `publications` 레코드 소스가 `items.jsonl`에서 색인하는 공개 코퍼스 문서·발표 객체. 예: `area: "palantir"`, `class: "documentation"`, `path: "palantir/docs/foundry/architecture-center/ontology-system.md"`.
² `search_release`: 불변 검색 인덱스 릴리스의 후보·게시·롤백 상태를 담는 온톨로지 소유 객체. 예: `status: "candidate"`, `parent`, `replaces`, `sealed_documentation`.
³ `publication_ruling`: 스튜어드가 특정 `publication`을 검색에서 제외하기 위해 열고 복원 시 닫는 판정 객체. 예: `status: "open"`, `reason`, `decided_at`.
⁴ `citation`: 결정이나 문서가 인용한 고정 코퍼스 구절을 기록하는 온톨로지 소유 객체. 예: `pinned: "palantir/docs/...:13-25@aaaaaaaaaaaa"`, `last_verdict: "exact"`.
⁵ `release_gate`: 부모가 없으면 통과하고, 부모가 있으면 부모가 가진 모든 클래스 점수가 하락하지 않고 `authority_defects`가 늘지 않을 때만 참을 돌려주는 SQL 함수. 예: `release_gate(candidate)`.
⁶ `withdrawn_items`: 현재 열린 `publication_ruling`의 `{item, path, ruling, reason}` 목록을 경로 순으로 돌려주는 SQL 함수. 예: `ont fn withdrawn_items`.
⁷ `served_releases`: 다른 `published` 릴리스가 `replaces`로 가리키지 않는 `published` 릴리스 개수를 세는 SQL 함수. 예: `served_releases(except: $replaces)`.
⁸ `corpus_intake`: `propose_release`와 `record_citation`만 허용된 수집·제안 역할. 예: `publish_release` 호출 시 `not_granted` 거부.
⁹ `corpus_steward`: `publish_release`, `rollback_release`, `withdraw_publication`, `restore_publication`만 허용된 게시·철회 역할. 예: `propose_release` 호출 시 `not_granted` 거부.
¹⁰ `plan_sha256`: `ont --sql-store DIR schema plan`이 산출하는 계획 JSON의 소문자 64자리 SHA-256 다이제스트. 예: `install.sh --plan-sha256 <digest>`.
