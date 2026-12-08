# o-mode 새 개발 플랫폼 환경 구축 가이드 (`BOOTSTRAP.md`)

이 문서는 macOS · Linux · Windows(WSL2 포함) 같은 새 개발 플랫폼에서 에이전트가 `o-mode` 코어를 구축하고, 현재 개발환경에 맞는 `o-mode` 플러그인을 구현 · 설치 · 검증해 **바로 `o-mode`로 개발할 수 있는 상태**까지 완수하는 런북이다.

- 저장소 개발 규칙과 불변 정책: [`../AGENTS.md`](../AGENTS.md)
- 개발환경별 플러그인 구현 · 설치 · 6대 기능 계약: [`PLUGIN-SPEC.md`](PLUGIN-SPEC.md)

---

## 0. 전체 구축 흐름 (원샷 완료 기준)

에이전트는 CLI와 허브만 설치하고 멈추지 않는다. 아래 4단계를 끝까지 통과해야 구축 완료다.

1. **환경 자동 감지 (`PLUGIN-SPEC.md` 0단계)**: OS(macOS · Linux · Windows/WSL2), 설치된 코딩 CLI(`grok`, `codex`, `omp` 등), 호스트 워크스페이스(A군: Herdr · Paseo · Loom · Orca / B군: tmux · Zellij · WezTerm · VS Code · 순수 CLI)를 판별한다.
2. **코어 구축 (1~6절)**: `omode-core` 빌드 · 설치, `~/.grok/config.toml` 표준 설정, `~/.o-mode/local.json` 생성, Docker `omode-hub` 기동, 정적 정책 투영(`sync`) 및 필요 시 상태 이관(`migrate`)을 마친다.
3. **환경별 `o-mode` 플러그인 구현 · 설치 · 연동 (7절 · `PLUGIN-SPEC.md` 1~5요건)**:
   - A군 도구에 플러그인이 이미 있으면 `sync --apply` + 허브 브리지 점검 + 데몬 재기동으로 연결한다.
   - A군 도구에 플러그인이 없거나 B군 환경이면 [`PLUGIN-SPEC.md`](PLUGIN-SPEC.md)의 6대 필수 계약대로 현재 환경에 맞는 플러그인/어댑터를 처음부터 구현 · 설치한다.
4. **즉시 개발 준비 E2E 검증 (8절 · `PLUGIN-SPEC.md` 6요건)**: 허브 WAL · `sync --check` · `root` 라이브 등록 · 테스트 이슈와 실제 워커 `spawn`/보고/정리 E2E · 로컬 문서 뷰어 HTTP 200 · `check-public` 0건을 모두 통과한 뒤 바로 쓸 명령과 URL을 출력한다.

---

## 1. 사전 요구사항 확인

먼저 아래 도구가 설치되어 있는지 확인한다.

- **Rust 1.85+** (Cargo Workspace, Rust edition 2024)
- **Docker Engine + Docker Compose v2** (`docker compose`)
- **Git**
- **Grok Build CLI (`grok`)**
- **호스트 워크스페이스**: 공식 4도구(Herdr, Paseo, Loom, Orca) 또는 기타 환경(tmux, Zellij, WezTerm, VS Code, 일반 터미널 CLI)

```bash
rustc --version
cargo --version
docker compose version
git --version
grok --version
```

Windows + WSL2 환경에서는 Docker Engine과 `omode-core` 빌드를 WSL2 Linux 안에서 돌린다.

---

## 2. 저장소 클론 및 `omode-core` 설치

저장소를 클론하고 릴리스 바이너리를 빌드해 `PATH`에 설치한다.
메모리가 빠듯한 WSL 환경에서는 `CARGO_BUILD_JOBS=2`로 낮춘다.

```bash
git clone https://github.com/BrownC98/o-mode-core.git /path/to/o-mode-core
cd /path/to/o-mode-core

CARGO_BUILD_JOBS=4 cargo build --release --workspace

mkdir -p ~/.local/bin
install -m 0755 target/release/omode-core ~/.local/bin/omode-core
```

`~/.local/bin`이 `PATH`에 없다면 셸 설정 파일(`~/.bashrc`, `~/.zshrc` 등)에 추가한다.

```bash
export PATH="$HOME/.local/bin:$PATH"
export OMODE_CORE_ROOT="/path/to/o-mode-core"
omode-core --help
```

저장소 밖 디렉터리에서 `omode-core sync`를 실행할 때는 `--repo-root /path/to/o-mode-core`를 넘기거나 환경 변수 `OMODE_CORE_ROOT=/path/to/o-mode-core`를 둔다.

---

## 3. Grok Build CLI 표준 설정

`o-mode`는 `cursor` CLI 대신 `grok`(Grok Build CLI)을 쓴다.
에이전트 간 메시지가 턴 중간 안전 지점에 바로 주입되도록 `~/.grok/config.toml`에 아래 `[ui]` 설정을 넣는다.

```toml
[ui]
permission_mode = "always-approve"
follow_up_behavior = "steer"
```

- **Windows + WSL2 병행 환경**: WSL(`~/.grok/config.toml`)과 Windows(`/mnt/c/Users/<username>/.grok/config.toml`) 양쪽 파일에 같은 `[ui]` 설정을 넣는다.
- **폴더 신뢰(`--trust`)**: `policy/programs.json`의 기본 실행 명령은 `grok --always-approve --sandbox disabled --trust`다. 새 작업 폴더나 `git worktree`를 처음 열 때 `--trust`를 포함해 신뢰 확인 프롬프트로 멈추지 않게 한다.
- **ACP 실행(Paseo 등)**: `grok agent --always-approve stdio`를 쓴다.
- **모델 불변 규칙**: `designer`만 `claude-opus-5-5` · `medium`, 그 밖의 모든 Grok 역할과 `baton` 기본값은 `gemini-4-neon` · `high`로 고정한다.

---

## 4. 머신별 로컬 설정(`~/.o-mode/local.json`)과 환경 변수

머신마다 다른 경로와 로컬 덮어쓰기는 Git 밖 `~/.o-mode/local.json`에 둔다.

```bash
mkdir -p ~/.o-mode
cp /path/to/o-mode-core/policy/local.example.json ~/.o-mode/local.json
```

### `~/.o-mode/local.json` 주요 필드

| 필드 | 의미 |
|---|---|
| `backupDir` | `omode-core sync --apply` 실행 시 변경 전 파일을 백업할 경로 (기본값 `~/.o-mode/backups`) |
| `roleFilesDir` | 머신별 역할 본문(`<key>.md`) 덮어쓰기 디렉터리 (없으면 저장소 `roles/*.md` 사용) |
| `roleOverrides` | 전역 역할 덮어쓰기(예: `worker-easy`의 로컬 빠른 모델). Grok 불변 규칙 위반 시 거부됨 |
| `targets.herdr` | `enabled`, `rolesDir`, `programsJson`, `stateDir`(선택, 생략 시 `rolesDir` 상위 `.state` 추정), `roleOverrides` |
| `targets.paseo` | `enabled`, `pluginDir`, `configs[]`(`host`: `"WSL"` 또는 `"WIN"`, `configPath`, `grokCommand`), `roleOverrides` |
| `targets.loom` | `enabled`, `dbPath`, `includeDesigner` |
| `targets.orca` | `enabled`, `pluginDir`, `roleOverrides` |

설치하지 않은 도구는 그 타깃의 `"enabled": false`로 끈다.

### 허브 · 보안 관련 환경 변수 및 파일

허브 주소와 인증 토큰은 `local.json`이 아니라 CLI 플래그 또는 환경 변수로 넘긴다.

- `OMODE_HUB_URL`: 허브 기본 주소 (`--hub` 기본값: `http://127.0.0.1:47721`).
- `OMODE_HUB_TOKEN`: 선택적 공유 비밀 토큰. 설정하면 허브가 `/api/v1/health` 외 모든 API에서 `Authorization: Bearer <token>`(또는 `X-Omode-Token`) 인증을 강제한다. CLI는 `--token` 또는 이 환경 변수를 읽는다.
- `OMODE_CORE_ROOT`: `omode-core sync`가 저장소 루트를 찾을 때 쓰는 경로 (`--repo-root` 우선).
- `OMODE_HERDR_STATE_DIR`: `omode-core migrate`가 Herdr `.state`를 찾을 때 쓰는 경로 (`--state-dir` 우선).
- `~/.o-mode/public-denylist.txt` (또는 `OMODE_DENYLIST_FILE` / `--denylist`): 사내 도메인, 호스트명, 개인 계정명 같은 추가 금지어를 한 줄씩 적는다(`#` 주석 허용).

---

## 5. Docker 허브(`omode-hub`) 기동 및 검증

### 기동

```bash
cd /path/to/o-mode-core

# 기본 기동 (루프백 127.0.0.1:47721 바인딩)
docker compose -f hub/compose.yml up -d --build

# 선택: Bearer 토큰 인증 활성화
OMODE_HUB_TOKEN="<your-strong-token>" docker compose -f hub/compose.yml up -d --build
```

### 왜 SQLite WAL을 Named Volume(`omode_hub_data:/data`)에 두나

`omode-hub`은 SQLite를 `PRAGMA journal_mode=WAL`, `foreign_keys=ON`, `busy_timeout=5000`으로 연다.
Windows↔WSL 9P 바인드 마운트(`/mnt/c/...`)나 네트워크 파일시스템에 SQLite WAL 파일을 두면 파일 잠금과 `-shm` 공유 메모리 매핑이 어긋나 DB가 손상될 수 있다.
`hub/compose.yml`은 Linux ext4 Named Volume(`omode_hub_data:/data`)에 DB를 두고, 포트만 `127.0.0.1:47721:47721`로 노출해 WSL과 Windows 양쪽에서 안전하게 접속한다.

### 헬스체크 및 인증 검증

```bash
# 1. 허브 헬스 확인 (ok=true, journal_mode="wal", foreign_keys=true, busy_timeout=5000)
curl -fsS http://127.0.0.1:47721/api/v1/health

# 2. Docker 내장 헬스체크(omode-hub --healthcheck) 상태 확인
docker inspect --format '{{.State.Health.Status}}' omode-hub
```

`OMODE_HUB_TOKEN`을 켠 경우에는 인증 동작도 확인한다.

```bash
# 토큰 없이 보호 API 호출 -> HTTP 401 확인
curl -i http://127.0.0.1:47721/api/v1/issues

# Bearer 토큰 포함 호출 -> HTTP 200 확인
curl -fsS -H "Authorization: Bearer $OMODE_HUB_TOKEN" http://127.0.0.1:47721/api/v1/issues
```

---

## 6. 정적 정책 투영(`sync`) 및 상태 이관(`migrate`)

### 6-1. 정적 정책 투영 (`omode-core sync`)

```bash
# 1. 변경 미리 보기
omode-core sync --dry-run

# 2. 백업 후 적용 (backupDir/<timestamp>/ 자동 생성)
omode-core sync --apply

# 3. 드리프트 0건 검증 (종료 코드 0)
omode-core sync --check
```

일부 도구만 투영하려면 `--only herdr,paseo`(허용값: `herdr`, `paseo`, `loom`, `orca`)를 붙인다. 자동화 파싱이 필요하면 `--json`을 쓴다.

### 6-2. 기존 Herdr `.state` 이관 (`omode-core migrate`, 선택)

기존 Herdr `.state/*.json`(`issues.json`, `questions.json`, `docs.json`, `baton.json`, `inquiry-intake.json`)이 있는 머신에서만 실행한다. 원본 파일은 읽기만 한다.

```bash
# 1. 원본 건수 확인 (허브 쓰기 없음)
omode-core migrate --dry-run

# 2. 허브로 멱등 이관 (/api/v1/import/herdr-state)
omode-core migrate --apply

# 3. 원본과 허브 export 무손실 대조 (diff 0건 확인)
omode-core migrate --verify
```

---

## 7. 개발환경별 `o-mode` 플러그인 구현 · 설치 · 어댑터 연동

코어와 허브가 준비되면 현재 개발환경에 맞는 `o-mode` 플러그인을 완결한다. 상세 구현 명세는 [`PLUGIN-SPEC.md`](PLUGIN-SPEC.md)를 따른다.

### 7-1. 환경별 실행 분기

- **A군(Herdr · Paseo · Loom · Orca) + 기존 플러그인 있음**: `omode-core sync --apply && omode-core sync --check`로 정책을 맞추고, 허브 브리지(`OMODE_HUB_URL=http://127.0.0.1:47721`) 연동 상태와 백그라운드 감시자 · 데몬 재기동을 확인한다.
- **A군 도구만 있고 `o-mode` 플러그인 없음**: [`PLUGIN-SPEC.md`](PLUGIN-SPEC.md)의 6대 필수 계약(에이전트 계층 · 허브 브리지와 오프라인 폴백 · `MOCK`/`DEC`/`RPT` 문서와 로컬 뷰어 · 바통 전환 · `merge-ci-flow` 프롬프트 주입 · 라이브 준비 검증)을 그 도구의 확장 구조에 맞춰 구현 · 설치한다.
- **B군(tmux · Zellij · WezTerm · VS Code · 순수 터미널 CLI 등)**: [`PLUGIN-SPEC.md`](PLUGIN-SPEC.md)에 따라 네이티브 `omode` CLI · 감시자 · 로컬 문서 뷰어(또는 IDE 패널)를 구현 · 설치하고, 아래 7-2 ~ 7-4 규약으로 `o-mode-core`와 연결한다.

### 7-2. 표준 런타임 URI 형식

모든 에이전트 주소는 `<tool>://<host>/<id>` 형식을 따른다(예: `herdr://win/t101`, `paseo://wsl/a1`, `loom://local/n1`, `orca://main/wt-1`).

- 현재 `crates/omode-common/src/models.rs`의 `SUPPORTED_RUNTIMES`는 `herdr`, `paseo`, `loom`, `orca` 4개 스킴을 허용한다.
- 새 환경(예: `tmux`, `zellij`, `wezterm`, `vscode`, `cli`)을 연동할 때는 `SUPPORTED_RUNTIMES`에 새 `<tool>` 스킴을 추가하고 `crates/omode-common/src/models.rs` 단위 테스트를 갱신한 뒤, `omode-core`와 Docker `omode-hub`을 다시 빌드 · 기동한다.

### 7-3. 허브 REST API 브리지 계약 및 로컬 폴백

새 플랫폼의 브리지는 아래 허브 REST API를 1차로 호출한다(`OMODE_HUB_TOKEN`이 있으면 `Authorization: Bearer <token>` 헤더 포함).

| 용도 | 메서드와 경로 |
|---|---|
| 헬스체크 (인증 면제) | `GET /api/v1/health` |
| 허브 요약 상태 | `GET /api/v1/status` |
| 런타임 통합 뷰 | `GET /api/v1/cross-view` (`?runtime=...&status=...&project=...`) |
| 런타임 간 인계 | `POST /api/v1/handoff` |
| 정적 정책 조회 | `GET /api/v1/policy/{roles\|baton\|programs}` |
| 이슈 CRUD | `GET / POST /api/v1/issues`, `GET / PATCH /api/v1/issues/{id}` |
| TODO CRUD | `POST /api/v1/issues/{id}/todos`, `POST / PATCH / DELETE /api/v1/issues/{id}/todos/{todo_id}` |
| 사용자 질문 | `GET / POST /api/v1/questions`, `GET /api/v1/questions/{id}`, `POST /api/v1/questions/{id}/answer` |
| 문서 · 답변 | `GET / POST /api/v1/docs`, `GET /api/v1/docs/{id}`, `GET / POST /api/v1/docs/{id}/answers` |
| 바통 로그 | `GET / POST /api/v1/baton` (별칭 `/api/v1/baton/log`), `DELETE /api/v1/baton/{id}` |
| 문의 이력 | `GET / POST /api/v1/inquiries` (별칭 `/api/v1/inquiries/seen`), `DELETE /api/v1/inquiries/{iid}` |
| 런타임 에이전트 | `GET / POST / DELETE /api/v1/agents` (`DELETE`는 `?uri=...` 또는 `/api/v1/agents/{*uri}`), `GET /api/v1/agents/resolve?uri=...` |
| 감사 이벤트 | `GET /api/v1/events` (`?limit=...&kind=...`) |
| 상태 스냅샷 | `POST /api/v1/import/herdr-state`, `GET /api/v1/export/herdr-state` |

**허브 미응답 시 로컬 폴백 패턴**:

1. 브리지는 짧은 타임아웃(기본 1.5초)으로 `OMODE_HUB_URL`에 먼저 요청하고, CLI 종료 전 `flush`한다.
2. 연결 실패나 타임아웃이 나면 에이전트 작업을 멈추지 않고 로컬 캐시(`~/.o-mode/runtime/<env>/state/`)로 읽고 쓴다.
3. 허브가 복구되면 멱등 `POST`(업서트) 또는 스냅샷 import로 로컬 변경분을 허브에 맞춘다.

### 7-4. `crates/omode-cli/src/sync.rs` 투영 대상 추가 절차

1. `crates/omode-common/src/policy.rs`의 `TargetsConfig`에 새 타깃 구조체(`<Tool>Target`)를 추가하고 `policy/local.example.json`에 예시를 적는다.
2. `crates/omode-cli/src/sync.rs`에 `plan_<tool>(policy, target) -> Result<Vec<PlannedOp>>`를 구현한다. 역할 덮어쓰기마다 `normalize_program`과 `validate_role_invariants`를 반드시 호출하고, 파일 쓰기는 `plan_file_write`를 재사용한다.
3. `run_sync`의 `--only` 허용 목록과 실행 분기에 새 어댑터 이름을 추가한다.
4. `crates/omode-cli/tests/cli_integration.rs`에 `TempDir` 기반 `dry-run` → `apply`(백업 확인) → `check`(`drift=0`) 통합 테스트를 추가한다.
5. `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `omode-core check-public`을 돌려 모두 통과시킨다.

---

## 8. 최종 스모크 및 즉시 개발 준비 E2E 검증

구축을 마친 에이전트는 아래 **코어 스모크**와 **즉시 개발 준비 라이브 관문(5단계)**을 모두 실제로 실행해 통과해야 완료로 판정한다.

### 8-1. 코어 · 허브 · 정책 스모크

```bash
# 1. CLI 설치 확인
omode-core --help

# 2. Docker 허브 헬스 및 SQLite WAL 확인 (ok=true, journal_mode=wal)
curl -fsS http://127.0.0.1:47721/api/v1/health

# 3. CLI -> 허브 통신 및 상태 요약 (OMODE_HUB_TOKEN 설정 시 인증 포함) 확인
omode-core hub health
omode-core hub status

# 4. 활성 타깃 정책 드리프트 0건 확인
omode-core sync --check

# 5. Public 보안 스캔 0 findings 확인
omode-core check-public --root /path/to/o-mode-core
```

### 8-2. 즉시 개발 준비 라이브 관문 (`PLUGIN-SPEC.md` 요건 6)

1. **루트 에이전트 라이브 등록 확인**: 설치한 `o-mode` 플러그인이 현재 세션을 `root`로 등록한 뒤 `omode-core hub cross-view`에서 본인 URI가 살아 있는 에이전트로 조회되는지 확인한다.
2. **실제 워커 E2E 왕복 확인**: 테스트 이슈 1건을 생성하고 테스트 워커를 **실제 `spawn`**(드라이런 금지)해 TODO 완료(`done`)와 부모 보고 수신까지 확인한 뒤, 테스트 이슈를 닫고 테스트 워커를 정리한다.
3. **로컬 문서 뷰어/패널 기동 확인**: 로컬 뷰어 HTTP 서버(또는 IDE 패널 백엔드)를 띄우고 `curl -fsS -o /dev/null -w '%{http_code}' http://127.0.0.1:<viewer-port>/`로 `200` 응답을 확인한다.
4. **즉시 개발 시작 안내 출력**: 사용자에게 바로 개발을 시작할 수 있는 명령(`spawn`, `status`, `issue`, `ask`, `odoc`), 단축키/패널 위치, 로컬 문서 뷰어 URL, 허브 URL 및 검증 통과 요약을 출력한다.
