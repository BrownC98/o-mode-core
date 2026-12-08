# o-mode-core

Herdr · Paseo · Loom · Orca 4개 도구에서 o-mode 정적 정책과 동적 업무 상태를 한 정본(SSOT)으로 통합한다.

Unified Single Source of Truth (SSOT) in Rust for o-mode static policy, cross-tool sync adapters, and the Dockerized HTTP/JSON + SQLite WAL runtime hub across Herdr, Paseo, Loom, and Orca.

## 세팅법 / Quick Setup

에이전트에게 아래 한 줄을 복사해서 입력하세요.

```text
https://github.com/BrownC98/o-mode-core 를 클론해 AGENTS.md와 docs/BOOTSTRAP.md 절차대로 이 머신에 o-mode를 세팅해 줘: Rust release 빌드 후 ~/.local/bin/omode-core 설치와 OMODE_CORE_ROOT 설정, ~/.grok/config.toml에 [ui] permission_mode="always-approve"·follow_up_behavior="steer" 적용, 설치된 도구만 탐지해 ~/.o-mode/local.json 생성, hub/compose.yml로 Docker omode-hub 기동, omode-core sync --apply && omode-core sync --check 실행(기존 Herdr .state가 있으면 migrate --apply && --verify), docs/BOOTSTRAP.md 8절 스모크 검증 6단계를 모두 통과한 뒤 결과를 보고해.
```

### 원격 허브 연결 (다른 머신에서 기존 `omode-hub` 공유)

에이전트에게 아래 한 줄을 복사해서 입력하세요.

```text
docs/BOOTSTRAP.md 규칙대로 원격 omode-hub를 연결해 줘: 호스트는 OMODE_HUB_TOKEN을 켜고 공인 IP 직접 노출 없이 SSH 포트 포워딩이나 사설 Tailnet으로만 열고, 클라이언트는 OMODE_HUB_URL과 OMODE_HUB_TOKEN을 설정한 뒤 omode-core hub status와 omode-core hub cross-view로 연결을 확인해 보고해.
```

### 새 도구 연동 (IDE · 오케스트레이터 어댑터 추가)

에이전트에게 아래 한 줄을 복사해서 입력하세요.

```text
o-mode-core의 docs/BOOTSTRAP.md 7절 규약대로 새 도구 어댑터를 연동해 줘: 표준 런타임 URI(<tool>://<host>/<id>)와 허브 REST 브리지(오프라인 로컬 폴백 포함)를 붙이고, crates/omode-cli/src/sync.rs에 투영 타깃과 통합 테스트를 추가한 뒤 cargo test --workspace·cargo clippy --workspace --all-targets -- -D warnings·omode-core check-public 0건을 모두 통과시켜 보고해.
```

## 문서 / Documentation

- [`AGENTS.md`](AGENTS.md) — 에이전트·개발자 공용 개발 지침 (저장소 구조, 불변 정책, 병렬 협업, Public 보안 및 표준 검증 명령)
- [`docs/BOOTSTRAP.md`](docs/BOOTSTRAP.md) — 새 개발 플랫폼(macOS · Linux · Windows/WSL2)에서 `o-mode` 사용환경 구축 및 신규 어댑터 연동 런북

## 아키텍처 / Architecture

Rust Cargo Workspace (단일 언어 코드베이스):

1. **`crates/omode-common`** (`serde`, `serde_json`, `thiserror`, `chrono`, `regex`)
   - 정적 정책 스키마(`policy/roles.json`, `policy/baton.json`, `policy/programs.json`, `roles/*.md`) 및 머신별 로컬 설정(`~/.o-mode/local.json`, 저장소 밖).
   - 불변 규칙 검증:
     - `cursor` CLI는 쓰지 않고 `grok`(Grok Build CLI)으로 치환한다.
     - Grok 모델은 `designer`만 `claude-opus-5-5` · `medium`, 그 밖의 모든 Grok 실행은 `gemini-4-neon` · `high`로 고정한다.
   - 도메인 모델(`Issue`, `Todo`, `Question`, `Doc`, `DocAnswer`, `BatonEntry`, `InquirySeen`, `RuntimeAgent`) 및 표준 URI(`herdr://`, `paseo://`, `loom://`, `orca://`).
2. **`crates/omode-hub`** (`axum`, `tokio`, `tower-http`, `sqlx` SQLite WAL + `migrations/*.sql`, `tracing`)
   - WSL Docker Engine에서 `hub/compose.yml`로 실행하는 단일 소유자 SQLite WAL HTTP/JSON 데몬(`127.0.0.1:47721`).
   - ext4 Named Volume(`omode_hub_data:/data`) + `PRAGMA journal_mode=WAL`, `foreign_keys=ON`, `busy_timeout=5000`.
   - REST API: `/api/v1/health`, `/api/v1/status`, `/api/v1/cross-view`, `/api/v1/handoff`, `/api/v1/policy/{roles|baton|programs}`, `/api/v1/issues`, `/api/v1/issues/{id}/todos`, `/api/v1/questions`, `/api/v1/docs`, `/api/v1/baton/log`, `/api/v1/inquiries`, `/api/v1/agents`, `/api/v1/agents/resolve`, `/api/v1/events`, `/api/v1/import/herdr-state`, `/api/v1/export/herdr-state`.
   - `OMODE_HUB_TOKEN` 설정 시 `Authorization: Bearer <token>` 인증을 강제하고 `/api/v1/health`는 헬스체크용으로 유지한다.
   - 자체 `--healthcheck` 플래그로 `debian:bookworm-slim` 비루트 컨테이너에서 외부 도구 없이 헬스체크한다.
3. **`crates/omode-cli`** (`omode-core` 단일 바이너리: `clap`, `reqwest`, `sqlx`)
   - `omode-core sync`: Herdr · Paseo · Loom · Orca 4개 도구 단방향 투영 + 자동 백업(`--dry-run` / `--apply` / `--check`).
   - `omode-core migrate`: Herdr `.state/*.json` 읽기 전용 멱등 이관 및 무손실 검증(`--dry-run` / `--apply` / `--verify`).
   - `omode-core hub`: 허브 조회·갱신 CLI(`health`, `status`, `cross-view`, `handoff`, `issues`, `todos`, `questions`, `docs`, `agents`).
   - `omode-core check-public`: Public 저장소 보안 스캔(0 findings 강제).

## 사용법 / Usage

요구 환경: Rust 1.85+ (Cargo Workspace), Docker Engine (WSL).

```bash
# 0. 빌드 (WSL 메모리 안전을 위해 CARGO_BUILD_JOBS=4 권장)
CARGO_BUILD_JOBS=4 cargo build --release --workspace

# 1. 머신별 로컬 설정 준비 (Git 추적 대상 아님)
mkdir -p ~/.o-mode
cp policy/local.example.json ~/.o-mode/local.json

# 2. 4개 도구 정책 투영 및 드리프트 0건 확인
omode-core sync --dry-run
omode-core sync --apply
omode-core sync --check

# 3. Docker 허브 기동 및 헬스 확인
docker compose -f hub/compose.yml up -d --build
curl http://127.0.0.1:47721/api/v1/health

# 4. Herdr .state 멱등 이관 및 무손실 검증 (원본 읽기 전용)
omode-core migrate --dry-run
omode-core migrate --apply
omode-core migrate --verify

# 5. 공용 허브 CLI
omode-core hub health
omode-core hub status
omode-core hub cross-view
omode-core hub agents list
omode-core hub issues list --status open
omode-core hub handoff --from herdr://win/t101 --to paseo://wsl/a1 --issue 1 --todo 1
```

## 테스트 및 Public 보안 검사 / Tests & Public Safety Check

```bash
CARGO_BUILD_JOBS=4 cargo test --workspace
CARGO_BUILD_JOBS=4 cargo clippy --workspace --all-targets -- -D warnings
cargo run --bin omode-core -- check-public
```

`omode-core check-public`은 API 키·토큰·개인 이메일·비루프백 IP·개인 홈 경로·`.state/`·`*.db`·`local.json` 노출 여부를 검사한다. 머신별 추가 금지어가 필요하면 `~/.o-mode/public-denylist.txt`(저장소 밖)에 한 줄씩 적는다.
