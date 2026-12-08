# o-mode 새 개발 플랫폼 환경 구축 가이드 (`BOOTSTRAP.md`)

이 문서는 macOS · Linux · Windows(WSL2 포함) 같은 새 개발 플랫폼에서 에이전트가 `o-mode` 사용환경을 처음부터 구축하고 검증하는 절차를 적는다.
저장소 개발 규칙과 불변 정책은 [`../AGENTS.md`](../AGENTS.md)를 본다.

---

## 1. 사전 요구사항 확인

먼저 아래 도구가 설치되어 있는지 확인한다.

- **Rust 1.85+** (Cargo Workspace, Rust edition 2024)
- **Docker Engine + Docker Compose v2** (`docker compose`)
- **Git**
- **Grok Build CLI (`grok`)**
- **선택적 오케스트레이터 도구**: Herdr, Paseo, Loom, Orca 또는 새로 연동할 플랫폼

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

## 7. 새 개발 플랫폼 · 새 오케스트레이터 어댑터 연동 규약

이 저장소에 없는 새 IDE, 터미널 매니저, 에이전트 런타임을 `o-mode`에 붙일 때 에이전트가 구현해야 할 최소 계약은 아래와 같다.

### 7-1. 표준 런타임 URI 형식

모든 에이전트 주소는 `<tool>://<host>/<id>` 형식을 따른다(예: `herdr://win/t101`, `paseo://wsl/a1`, `loom://local/n1`, `orca://main/wt-1`).

- 현재 `crates/omode-common/src/models.rs`의 `parse_runtime_uri`는 `herdr`, `paseo`, `loom`, `orca` 4개 스킴을 허용한다.
- 새 도구를 정식 지원할 때는 `parse_runtime_uri` 정규식에 새 `<tool>` 스킴을 추가하고 `crates/omode-common/src/models.rs` 단위 테스트를 함께 갱신한다.

### 7-2. 허브 REST API 브리지 계약 및 로컬 폴백

새 플랫폼의 브리지는 아래 허브 REST API를 호출한다(`OMODE_HUB_TOKEN`이 있으면 `Authorization: Bearer <token>` 헤더 포함).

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

1. 브리지는 짧은 타임아웃(권장 1~2초)으로 `OMODE_HUB_URL`에 먼저 요청한다.
2. 연결 실패나 타임아웃이 나면 에이전트 작업을 멈추지 않고 도구 자체 로컬 상태 저장소로 읽고 쓴다.
3. 허브가 복구되면 멱등 `POST`(upsert) 또는 스냅샷 import로 로컬 변경분을 허브에 맞춘다.

### 7-3. `crates/omode-cli/src/sync.rs` 투영 대상 추가 절차

1. `crates/omode-common/src/policy.rs`의 `TargetsConfig`에 새 타깃 구조체(`<Tool>Target`)를 추가하고 `policy/local.example.json`에 예시를 적는다.
2. `crates/omode-cli/src/sync.rs`에 `plan_<tool>(policy, target) -> Result<Vec<PlannedOp>>`를 구현한다. 역할 덮어쓰기마다 `normalize_program`과 `validate_role_invariants`를 반드시 호출하고, 파일 쓰기는 `plan_file_write`를 재사용한다.
3. `run_sync`의 `--only` 허용 목록과 실행 분기에 새 어댑터 이름을 추가한다.
4. `crates/omode-cli/tests/cli_integration.rs`에 `TempDir` 기반 `dry-run` → `apply`(백업 확인) → `check`(`drift=0`) 통합 테스트를 추가한다.
5. `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `omode-core check-public`을 돌려 모두 통과시킨다.

---

## 8. 최종 스모크 검증 체크리스트 (6단계)

구축을 마친 에이전트는 아래 6개 명령을 순서대로 실행해 모두 성공(종료 코드 `0`)해야 구축 완료로 판정한다.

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

# 5. 허브 통합 뷰 및 주요 도메인 API 읽기 검증
omode-core hub cross-view
omode-core hub agents list
omode-core hub issues list --status open

# 6. Public 보안 스캔 0 findings 확인
omode-core check-public --root /path/to/o-mode-core
```
