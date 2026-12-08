# o-mode 개발환경별 플러그인 구현 · 설치 명세서 (`PLUGIN-SPEC.md`)

이 문서는 에이전트가 어떤 개발환경에서든 실제 동작하는 `o-mode` 플러그인과 런타임 어댑터를 처음부터 구현 · 설치 · 검증하는 실행형 명세서다.
저장소 규칙과 불변 정책은 [`../AGENTS.md`](../AGENTS.md), 코어 빌드와 허브 구축 절차는 [`BOOTSTRAP.md`](BOOTSTRAP.md)를 따른다.

---

## 0단계: 사용자 개발환경 자동 감지 매트릭스

구현을 시작하기 전에 현재 머신의 OS, 코딩 에이전트 CLI, 호스트 워크스페이스를 감지해 A군과 B군 중 어느 경로로 갈지 정한다.

### 0-1. OS · 컨테이너 · 코딩 에이전트 CLI 감지

```bash
# OS · WSL2 · Docker 확인
uname -s -m
grep -qi microsoft /proc/version 2>/dev/null && echo "ENV=WSL2" || echo "ENV=NATIVE"
docker compose version

# 설치된 코딩 에이전트 CLI 확인
for bin in grok codex omp pi hermes claude; do
  command -v "$bin" >/dev/null 2>&1 && echo "CLI_FOUND=$bin ($(command -v "$bin"))"
done
```

**불변 정책 (구현 시 예외 없이 강제한다)**:

- `cursor` CLI는 쓰지 않는다. 모든 `cursor` 값은 `grok`(Grok Build CLI)으로 치환한다.
- `claude`는 기본 직무에 쓰지 않는다. 사용자가 `--force-program`으로 명시 요청할 때만 예외로 허용한다.
- Grok 모델과 추론 강도는 역할별로 고정한다.
  - `designer`: `claude-opus-5-5` · `medium`
  - 그 밖의 모든 Grok 역할(`lead`, `planner`, `inquiry-resolver`, 직무 없는 기본값)과 `baton` 기본값: `gemini-4-neon` · `high`
- Grok 기본 실행 명령은 `grok --always-approve --sandbox disabled --trust`다(`policy/programs.json`). ACP 연동은 `grok agent --always-approve stdio`를 쓴다.
- `~/.grok/config.toml`의 `[ui]` 섹션에 `permission_mode = "always-approve"`와 `follow_up_behavior = "steer"`를 넣는다(Windows + WSL2 병행 시 양쪽 모두 적용).

### 0-2. 호스트 워크스페이스 분류 (A군 · B군)

| 분류 | 환경 | 감지 기준 | 플러그인 존재 시 | 플러그인 미설치 시 |
|---|---|---|---|---|
| **A군 (공식 4도구)** | **Herdr** | `herdr` / `hc` / `hc.exe` 또는 `<herdr-config>/programs.json` | `~/.o-mode/local.json`에 `targets.herdr` 등록 → `omode-core sync --apply && omode-core sync --check` → 허브 브리지 점검 → 데몬 재기동 | `<herdr-config>/mods/o-mode`에 `omode.cjs`, `state.cjs`, `hub-bridge.cjs`, `reap.cjs`, `docs/odoc.cjs`, `agent/roles/*.md`를 1~6절 계약대로 구현 · 설치 |
| **A군 (공식 4도구)** | **Paseo** | `paseo` 또는 `~/.paseo/config.json` | `targets.paseo` 등록 → `sync --apply && --check` → `server/hub-bridge.ts` 연동 확인 → Paseo 플러그인 리로드 | `<paseo>/plugin/o-mode`에 `server/omode.ts`, `server/issues.ts`, `server/o-doc.ts`, `server/hub-bridge.ts`를 1~6절 계약대로 구현 · 설치하고 `~/.paseo/config.json`에 ACP `grok` 등록 |
| **A군 (공식 4도구)** | **Loom** | `loom` 또는 `~/.loom/loom.db` | `targets.loom` 등록 → `sync --apply && --check` → `loom hub inspect` · `sync` 확인 | `src/hub_bridge.rs`에 `~/.loom/loom.db` `SQLITE_OPEN_READ_ONLY` 읽기 + `loom hub inspect\|sync\|query\|unregister` 구현 · 설치(기존 `loom.db` 스키마 파괴 금지) |
| **A군 (공식 4도구)** | **Orca** | `orca` 또는 `omo` / `orca-omode` | `targets.orca` 등록 → `sync --apply && --check` → `omo hub status` 확인 | `<orca-omode>`에 `src/cli.ts`, `src/store.ts`, `src/coordinator.ts`, `src/questions.ts`, `src/documents.ts`, `src/hub-bridge.ts`를 1~6절 계약대로 구현 · 설치 |
| **B군 (기타 환경)** | **tmux / Zellij / WezTerm** | `$TMUX` · `tmux`, `$ZELLIJ` · `zellij`, `$WEZTERM_PANE` · `wezterm` | 기존 `~/.local/bin/omode` 점검 → 허브 연동 · 감시자 · 뷰어 재확인 | 네이티브 세션 · 패널 제어 기반 `omode` CLI(`~/.local/bin/omode`), 백그라운드 감시자(`omode-watch`), 로컬 문서 뷰어(`127.0.0.1:<port>`)를 1~6절 계약대로 구현 · 설치 |
| **B군 (기타 환경)** | **VS Code / IDE** | `$TERM_PROGRAM=vscode` 또는 `code` CLI | 기존 확장/태스크 · `omode` CLI 점검 | VS Code 확장(또는 `.vscode/tasks.json` + 웹뷰 사이드바 패널) + 통합 터미널 `omode` CLI 오케스트레이터를 1~6절 계약대로 구현 · 설치 |
| **B군 (기타 환경)** | **순수 터미널 CLI** | 위 도구 미감지 (일반 셸 워크스페이스) | 기존 `~/.local/bin/omode` 점검 | 멀티프로세스/PTY 오케스트레이터 `~/.local/bin/omode` + 로컬 상태(`~/.o-mode/runtime/cli/`) + 로컬 문서 뷰어(`127.0.0.1:<port>`)를 1~6절 계약대로 구현 · 설치 |

#### B군 환경에서 `o-mode-core` 런타임 URI · 동기화 연결 절차

`omode-hub`의 `POST /api/v1/agents`, `GET /api/v1/cross-view`, `POST /api/v1/handoff`는 `crates/omode-common/src/models.rs`의 `SUPPORTED_RUNTIMES`에 등록된 스킴만 허용한다.
B군 새 런타임(예: `tmux`, `zellij`, `wezterm`, `vscode`, `cli`)을 붙일 때는 아래 순서를 따른다.

1. `crates/omode-common/src/models.rs`의 `SUPPORTED_RUNTIMES` 배열에 새 `<tool>` 스킴을 추가하고 단위 테스트를 갱신한다.
2. 정적 정책 투영이 필요하면 `crates/omode-common/src/policy.rs`(`TargetsConfig`)와 `crates/omode-cli/src/sync.rs`(`plan_<tool>`, `--only` 허용 목록)에 새 타깃을 추가한다(`BOOTSTRAP.md` 7-4절 참조).
3. `CARGO_BUILD_JOBS=4 cargo build --release --workspace`로 `omode-core`를 다시 설치하고, `docker compose -f hub/compose.yml up -d --build`로 `omode-hub`을 다시 기동한다.
4. 머신별 경로 · 덮어쓰기 · 비밀값은 저장소에 넣지 않고 Git 밖 `~/.o-mode/local.json`과 환경 변수에만 둔다.

---

## 필수 구현 기능 계약 (Complete o-mode Plugin Contract)

모든 환경의 `o-mode` 플러그인(A군 신규 구현과 B군 네이티브 구현 모두)은 아래 **6대 필수 요건**을 빠짐없이 구현해야 한다.

---

### 요건 1. 에이전트 계층 · 수명주기

플러그인은 역할 계층과 에이전트 수명주기를 일관되게 관리한다.

#### 1-1. 역할 모드와 게이트

- 각 세션은 `root`, `worker`, `off` 중 하나의 역할을 가진다.
  - `root`: 사용자와 직접 대화하고 하위 에이전트에게 일을 나누는 최상위 세션(워크스페이스당 1개).
  - `worker`: 부모(`parent` URI)에게 보고하는 하위 세션.
  - `off`: 일반 터미널(플러그인 개입 금지).
- `omode gate`(또는 동등한 검사 명령)는 현재 세션이 활성 `o-mode` 세션이면 종료 코드 `0`과 역할(`root` 또는 `worker`)을 출력하고, 아니면 `0`이 아닌 코드를 반환한다.

#### 1-2. `spawn` (하위 에이전트 생성)

`omode spawn --as <role> --task "<임무와 완료 조건>" [--issue <id>] [--todo <n[,m]>] [--cwd <dir>] [--parent <uri>]`

1. `policy/roles.json`과 `roles/<role>.md`(또는 허브 `GET /api/v1/policy/roles`)에서 직무 정의를 읽는다.
   - 표준 8개 직무: `lead`, `planner`, `designer`, `worker-easy`, `worker-mid`, `worker-high`, `reviewer`, `inquiry-resolver`.
2. `policy/programs.json`의 명령 템플릿과 Grok 불변 규칙을 적용한다.
   - `program == "cursor"`이면 `grok`으로 치환한다.
   - `program == "grok"`이면 `designer`는 `--model claude-opus-5-5 --effort medium`, 나머지 모든 역할은 `--model gemini-4-neon --effort high`로 고정하고 `--always-approve --sandbox disabled --trust`를 포함한다.
   - `codex`, `omp` 등 다른 CLI도 각 직무 설정을 따르며, 임의로 `claude`를 덮어쓰지 않는다.
3. 환경의 실행 단위(Herdr 터미널, Paseo 에이전트, tmux/Zellij/WezTerm 패널, VS Code 터미널, PTY 프로세스)를 생성하고 표준 URI `<tool>://<host>/<id>`를 부여한다.
4. `--issue`와 `--todo`가 있으면 허브(및 로컬 상태)의 그 TODO 담당자를 새 에이전트 URI로 바인딩하고 상태를 `doing`으로 바꾼다. `--issue`만 있으면 임무 TODO를 자동 추가하고, 둘 다 없으면 임무 제목으로 새 이슈를 만든다.
5. 새 에이전트를 허브 `POST /api/v1/agents`에 등록한다(`uri`, `role`, `program`, `model`, `effort`, `status="active"`, `parent_uri`, `project`).

#### 1-3. 조회 · 메시지 전달 · 유휴 회수

| 기능 | 최소 동작 계약 |
|---|---|
| `status` | `root`부터 모든 하위 에이전트를 부모-자식 트리로 출력한다(URI · 직무 · 프로그램 · 모델 · 상태 · 담당 TODO). |
| `send <target> <msg>` | 대상 에이전트 세션에 메시지를 전달한다. Grok `steer` 모드에서 턴 중간 안전 지점에 주입되게 한다. |
| `read <target> [--lines N]` | 대상 에이전트의 최근 출력 버퍼를 읽는다. |
| `keep <target>` | 상주 에이전트 보호 플래그를 붙여 자동 회수 대상에서 제외한다. |
| `reap [--dry]` | 종료 조건을 모두 충족한 유휴 워커를 자동 정리한다. |

**자동 회수(`reap`) 보호 규칙**:

- **절대 회수 금지**: `root`, `lead` 직무, `keep` 표시 에이전트, 감시자/뷰어/일반 셸.
- **회수 조건(모두 충족 시 90초 유예 후 종료 · 삭제)**:
  1. 맡은 `todo` · `doing` 항목이 `0`건.
  2. 미답변 `ask` 질문이 `0`건.
  3. 살아 있는 하위 워커가 `0`개.
  4. 상태가 `idle` / `finished`이고 마지막 메시지 전송 이후 90초 이상 경과.
- 이미 종료된(`exit` · `killed`) 워커 잔여 세션은 30초 후 정리하고, 미완료 TODO가 남아 있으면 부모(없으면 `root`)에게 `todo` 상태로 되돌린다.

---

### 요건 2. `omode-hub` (`127.0.0.1:47721`) 1차 연동 + 오프라인 폴백

모든 동적 상태(이슈 · TODO · 질문 · 문서 · 에이전트 · 바통 로그)는 `omode-hub` REST API를 1차 정본으로 쓴다.

#### 2-1. 공통 클라이언트 규약

- 환경 변수:
  - `OMODE_HUB_URL`: 기본 `http://127.0.0.1:47721`
  - `OMODE_HUB_TOKEN`: 설정 시 모든 보호 API에 `Authorization: Bearer <token>` 헤더 첨부
  - `OMODE_HUB_TIMEOUT_MS`: 기본 `1500` (1.5초 짧은 타임아웃으로 작업 차단 방지)
  - `OMODE_HUB_DISABLE=1`: 단위 테스트에서 라이브 허브 오염 차단
- **종료 전 `flush`**: CLI 단발 명령은 비동기 허브 요청이 완료되거나 타임아웃될 때까지 `flush`한 뒤 프로세스를 종료한다.
- **전역 ID 충돌 방지**: 로컬 카운터를 `1`부터 쓰는 플러그인은 새 이슈(`POST /api/v1/issues`)와 새 질문(`POST /api/v1/questions`) 생성 시 `id` 필드를 보내지 않고 허브가 발급한 전역 ID를 저장 · 재사용한다.
- **문서 답변 직렬화**: `POST /api/v1/docs/{id}/answers` 호출 전에 `POST /api/v1/docs` 메타데이터 업서트를 먼저 완료해 `404` 경쟁을 막는다.

#### 2-2. 필수 REST 엔드포인트 매핑

| 도메인 | 메서드 · 경로 | 용도 |
|---|---|---|
| 헬스 · 요약 | `GET /api/v1/health`, `GET /api/v1/status` | SQLite WAL 확인, 전체 집계 조회 |
| 통합 뷰 · 인계 | `GET /api/v1/cross-view`, `POST /api/v1/handoff` | 멀티 런타임 에이전트/이슈 통합 조회, 런타임 간 인계 |
| 정적 정책 | `GET /api/v1/policy/{roles\|baton\|programs}` | 정책 JSON 원격 조회 |
| 이슈 · TODO | `GET/POST /api/v1/issues`, `PATCH /api/v1/issues/{id}`, `POST /api/v1/issues/{id}/todos`, `PATCH/DELETE /api/v1/issues/{id}/todos/{todo_id}` | 이슈 · TODO 생성/시작/완료/삭제 (모든 TODO 완료 시 이슈 자동 닫기) |
| 질문 · 답변 | `GET/POST /api/v1/questions`, `POST /api/v1/questions/{id}/answer` | 사용자 선택지 질문 등록 및 답변 기록 |
| 문서 · 답변 | `GET/POST /api/v1/docs`, `GET /api/v1/docs/{id}`, `POST /api/v1/docs/{id}/answers` | `MOCK`/`DEC`/`RPT` 문서 등록 및 사용자 결정 기록 |
| 에이전트 | `GET/POST/DELETE /api/v1/agents` (`?uri=...`), `GET /api/v1/agents/resolve?uri=...` | 라이브 에이전트 등록 · 조회 · 유령 해제 |
| 바통 로그 | `GET/POST /api/v1/baton/log` | 장애 · 한도 전환 이력 기록 |

#### 2-3. 오프라인 폴백 및 백그라운드 동기화 루프

1. **오프라인 폴백**: 허브가 응답하지 않거나 타임아웃되면 에러로 에이전트 작업을 멈추지 않는다. 로컬 JSON 캐시(`~/.o-mode/runtime/<env>/state/`)에 즉시 기록하고 작업을 이어간다.
2. **복구 재동기화**: 허브가 다시 `200 OK`를 반환하면 미전송 로컬 변경분을 멱등 `POST` 업서트로 허브에 맞춘다.
3. **백그라운드 감시자(`omode-watch`)**:
   - 주기적으로(권장 10~15초) 현재 환경의 살아 있는 에이전트 목록을 조사해 `POST /api/v1/agents`로 등록 · `seen_at`을 갱신한다.
   - 이미 종료된 유령 에이전트는 `DELETE /api/v1/agents?uri=<percent-encoded-uri>`로 즉시 해제한다.
   - 유휴 워커 회수(`reap`)와 미완료 TODO 부모 반환을 함께 실행한다.

---

### 요건 3. 문서 · 의사결정(`MOCK` / `DEC` / `RPT`) 및 로컬 뷰어

사용자에게 보여 주는 목업, 의사결정, 경과 보고는 표준 HTML 문서와 로컬 뷰어로 제공한다.

#### 3-1. 문서 생성 · 검증 도구 (`odoc`)

- 지원 종류 3종:
  - `mockup` (`MOCK-001`): 화면 구현 전 시안 비교 및 승인
  - `decision` (`DEC-001`): 되돌리기 어렵거나 비용이 큰 선택 승인
  - `progress` (`RPT-001`): 문제 상황 → 원인 → 대응 조치 → 조치 전 · 후 스크린샷 보고
- **자체 완결 단일 HTML 규약**:
  - 외부 CSS · JS · 폰트 · 이미지 링크와 상대 경로를 쓰지 않는다. 모든 이미지는 `data:image/png;base64,...` 같은 Data URL로 내장한다.
  - 제목 바로 아래에 **결론 2문장(`BLUF`)**(결과 또는 권고안 + 사용자가 할 일)을 둔다.
  - 사실(`class="fact"`)과 판단(`class="opinion"`)을 구분 표시한다.
  - 결정 상자 하나에 질문 하나를 두고, 선택지 2~4개(권장 1개 표시) + 라디오 선택 + **기타 의견** 자유 입력 칸을 제공한다.
  - 모든 이미지는 클릭 시 확대되는 내장 라이트박스를 제공한다.
  - 새 버전(`v2`, `v3`)에서는 이번에 답할 **열린 결정을 맨 위**에 두고, 이미 확정된 결정은 아래 **닫힌 `<details>`** 안에 분리한다.
- **`odoc check <file>` 검증**: 미치환 플레이스홀더(`{{...}}`), 외부 리소스 링크, 결정 순서 위반을 검사해 통과 시 허브 `POST /api/v1/docs`에 업서트한다.

#### 3-2. 로컬 웹 뷰어(또는 IDE 패널)와 답변 전달 흐름

플러그인은 `127.0.0.1:<viewer-port>`(기본 권장 `47722` 또는 환경별 가용 루프백 포트)에서 동작하는 로컬 웹 뷰어(또는 VS Code 웹뷰 패널)를 제공한다.

1. **표시 탭**: 이슈 · TODO 보드, 열린 질문(`Q`), 문서(`MOCK`/`DEC`/`RPT`) 뷰어, 라이브 에이전트 트리(`cross-view`).
2. **사용자 답변 제출 흐름**:
   - 사용자가 뷰어에서 질문 또는 문서 결정 상자의 선택지(또는 기타 의견)를 고르고 제출 버튼을 누른다.
   - 뷰어 백엔드는 허브 `POST /api/v1/questions/{id}/answer` 또는 `POST /api/v1/docs/{id}/answers`에 답변을 저장한다.
   - 동시에 `send` 명령으로 담당 에이전트(없으면 `root`)에게 `[o-mode 답 Q<id>] ...` 또는 `[o-mode <DOC-ID>] 답변 / D1: ...` 형식의 메시지를 즉시 전달한다.
3. **보안**: 뷰어는 반드시 `127.0.0.1` 루프백에만 바인딩하고, CORS 전체 허용(`*`)을 열지 않는다.

---

### 요건 4. 바통(Baton) 장애 · 한도 전환

에이전트가 사용량 한도(rate limit / quota)나 연속 장애로 멈출 때 자동으로 작업을 이어받는다.

1. `policy/baton.json`(또는 `GET /api/v1/policy/baton`)에서 `targetProvider` (`grok`), `defaultModel` (`gemini-4-neon`), `defaultEffort` (`high`), `table`, `switchTemplate`을 읽는다.
2. 감시자 또는 래퍼가 사용량 한도 · 반복 오류를 감지하면 아래 순서로 전환한다.
   - 현재 에이전트의 작업 맥락(이슈 · TODO · 변경 파일 · 최근 출력 요약)을 추출한다.
   - `table` 규칙으로 대체 모델과 추론 강도를 고른다(`designer`는 `claude-opus-5-5` / `medium`, 그 외는 `gemini-4-neon` / `high`).
   - `switchTemplate`에 맥락 요약을 채워 새 `grok` 에이전트를 같은 작업 폴더 · 같은 부모 · 같은 TODO에 바인딩해 띄운다.
3. 전환 결과를 허브 `POST /api/v1/baton/log`에 기록한다.

```json
{
  "from": "<tool>://<host>/<old-id>",
  "to": "<tool>://<host>/<new-id>",
  "kind": "quota-fallback",
  "model": "gemini-4-neon",
  "effort": "high",
  "reason": "provider usage limit reached"
}
```

---

### 요건 5. 병렬 협업(`merge-ci-flow`) & 루트/워커 프롬프트 자동 주입

`spawn`으로 새 에이전트를 띄울 때 그 직무의 본문(`roles/<role>.md`)과 공용 협업 지침을 초기 프롬프트에 자동 주입한다.

#### 자동 주입 필수 블록

1. **세션 정체성**: 역할(`root` / `worker`), 본인 URI(`<tool>://<host>/<id>`), 보고 대상(`parent` URI), 할당 이슈 · TODO 번호, 완료 명령(`omode todo done <issue> <todo>`).
2. **병렬 분할 규약 (`merge-ci-flow`)**:
   - 독립 모듈 · 크레이트 · 화면/백엔드 작업은 직렬로 몰지 않고 병렬 분할한다.
   - 순서: ① 공통 계약(타입 · 스키마 · 인터페이스) 선행 커밋 → ② 겹치지 않는 파일 범위(disjoint edit scope)와 독립 `git worktree`로 워커 병렬 `spawn` → ③ 핫스팟 파일(루트 설정 · 공통 모듈 · 엔트리)은 병합 시 1회 직렬 통합.
   - 작업과 검증이 끝난 `git worktree`는 미병합 커밋과 산출물을 확인한 뒤 즉시 회수한다.
3. **기획자(`planner`) 컨텍스트 보존**: 단일 불가분 안건이 아니면 세부 조사 · 구현 · 검증 · 리뷰를 워커와 리뷰어에게 위임한다.
4. **독립 리뷰**: `main` 병합, 고위험 변경, 화면 변경 전에는 구현자와 다른 독립 `reviewer`가 완료 조건과 diff를 판정한다.
5. **단순화 원칙**: 요구 없는 새 부품, 중복 구현, 같은 상태의 이중 관리를 넣지 않는다.

---

### 요건 6. 즉시 개발 준비 완료 검증 (End-to-End Live Readiness Gate)

에이전트는 단순 빌드나 `/health` 확인으로 끝내지 않는다.
아래 **5개 라이브 관문**을 모두 실제로 실행해 통과한 뒤에만 구축 완료를 선언한다.

| 관문 | 필수 실행 검증 | 합격 기준 |
|---|---|---|
| **1. 허브 · 정책 정합성** | `curl -fsS http://127.0.0.1:47721/api/v1/health` 및 `omode-core sync --check` | `ok=true`, `journal_mode="wal"`, `drift=0` (종료 코드 `0`) |
| **2. 루트 라이브 등록** | 플러그인이 현재 세션을 `root`로 등록 후 `omode-core hub cross-view` 실행 | `agents_by_runtime`에 현재 세션 URI가 `active` 상태로 조회됨 |
| **3. 실제 워커 E2E 왕복** | 테스트 이슈 1건 생성 → 테스트 워커 1회 **실제 `spawn`**(드라이런 금지) → 워커가 `todo done` 실행 및 부모로 보고 수신 → 테스트 이슈 닫기 · 워커 정리 | 실제 에이전트 프로세스 기동 · 보고 수신 · 이슈 종료 · 잔여 유령 `0`건 확인 |
| **4. 로컬 문서 뷰어 기동** | 로컬 문서 뷰어(또는 IDE 패널 백엔드) 기동 후 HTTP 확인 | `curl -fsS -o /dev/null -w '%{http_code}' http://127.0.0.1:<viewer-port>/` 결과 `200` |
| **5. 즉시 개발 시작 안내** | 사용자에게 바로 쓸 수 있는 운영 요약 출력 | 아래 4항목 모두 포함: ① `spawn`/`status`/`issue`/`ask`/`odoc` 실행 명령 ② 단축키 또는 패널 위치 ③ 로컬 뷰어 URL과 허브 URL ④ 검증 통과 증거 요약 |

---

## 구현 · 배포 전 보안 및 품질 체크

- 머신별 경로, 토큰, 로컬 상태(`~/.o-mode/local.json`, `~/.o-mode/runtime/`, `.state/`, `*.db`)는 저장소 밖에 둔다.
- `o-mode-core` 저장소 코드를 수정했다면 아래 명령을 모두 통과한다.

```bash
CARGO_BUILD_JOBS=4 cargo test --workspace
CARGO_BUILD_JOBS=4 cargo clippy --workspace --all-targets -- -D warnings
omode-core check-public --root /path/to/o-mode-core
```
