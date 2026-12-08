# AGENTS.md — o-mode-core 개발 지침

이 문서는 `o-mode-core` 저장소에서 일하는 에이전트와 개발자의 공용 규칙을 적는다.
새 개발 플랫폼에서 `o-mode` 사용환경을 처음 구축할 때는 [`docs/BOOTSTRAP.md`](docs/BOOTSTRAP.md)를 따른다.

## 1. 저장소 역할과 구조

`o-mode-core`는 Herdr · Paseo · Loom · Orca에서 쓰는 `o-mode` 정적 정책과 동적 업무 상태를 한 정본(SSOT)으로 통합하는 Rust Cargo Workspace다.

- `crates/omode-common`: 정적 정책 스키마, 로컬 설정(`~/.o-mode/local.json`) 로더, 불변 규칙 검증(`validate_policy`), 도메인 모델, 표준 런타임 URI(`herdr://`, `paseo://`, `loom://`, `orca://`).
- `crates/omode-hub`: 단일 소유자 SQLite WAL HTTP/JSON 데몬(`axum`, `sqlx`, `migrations/0001_initial.sql`). 기본 바인딩은 `127.0.0.1:47721`이다.
- `crates/omode-cli`: `omode-core` 바이너리. 서브커맨드 `sync`, `migrate`, `hub`, `check-public`을 제공한다.
- `policy/`: 정적 SSOT 파일(`roles.json`, `baton.json`, `programs.json`)과 머신별 로컬 설정 템플릿(`local.example.json`).
- `roles/*.md`: 역할별 기본 지침 본문(`lead`, `planner`, `designer`, `worker-easy`, `worker-mid`, `worker-high`, `reviewer`, `inquiry-resolver`).
- `hub/`: Docker 허브 정의(`compose.yml`, `Dockerfile`).
- `docs/BOOTSTRAP.md`: 새 개발 플랫폼 환경 구축 및 신규 어댑터 연동 런북.
- `docs/PLUGIN-SPEC.md`: 개발환경 자동 감지 및 환경별 `o-mode` 플러그인 6대 필수 기능 구현 명세서.

## 2. 핵심 불변 정책

아래 규칙은 `crates/omode-common/src/policy.rs`의 `validate_policy`가 코드로 강제한다. 정책 파일이나 로컬 덮어쓰기에서 위반하지 않는다.

- `cursor` CLI는 쓰지 않는다. `cursor` 값은 `normalize_program`에서 `grok`(Grok Build CLI)으로 치환한다.
- Grok 모델과 추론 강도는 역할별로 고정한다.
  - `designer`: `claude-opus-5-5` · `medium`
  - 그 밖의 모든 Grok 역할과 `baton` 기본값: `gemini-4-neon` · `high`
- Grok Build 스티어링 설정: `~/.grok/config.toml`의 `[ui]` 섹션에 `follow_up_behavior = "steer"`를 둔다. 에이전트 간 메시지가 턴 중간 안전 지점에 바로 들어오게 한다.

## 3. 협업 · 병렬 개발 규칙

- **병렬 우선**: 모듈·크레이트·문서처럼 독립된 작업은 직렬로 몰지 않고 병렬로 나눈다.
  1. 공통 계약(타입·스키마·인터페이스)을 먼저 커밋한다.
  2. 겹치지 않는 파일 범위(disjoint edit scope)와 별도 `git worktree`로 워커를 동시에 실행한다.
  3. 핫스팟 파일(루트 `Cargo.toml`, `crates/omode-common`, `main.rs`)은 병합 담당자가 한 번에 직렬 통합한다.
- **기획자 컨텍스트 보존**: `planner`는 단일 불가분 건이 아니면 세부 조사·구현·검증·리뷰를 워커와 리뷰어에게 위임한다.
- **독립 리뷰**: `main` 반영 전에 구현 에이전트와 다른 독립 리뷰어가 완료 조건과 diff를 검증한다.
- **워크트리 정리**: 작업과 검증이 끝난 `git worktree`는 미병합 커밋과 산출물을 확인한 뒤 즉시 회수한다.
- **단순화 원칙**: 요구 없는 새 부품, 중복 구현, 같은 상태의 이중 관리를 넣지 않는다.

## 4. Public 저장소 보안 및 커밋 규칙

이 저장소는 Public 저장소다. 아래 정보는 코드·문서·테스트·커밋 어디에도 넣지 않는다.

- API 키, 토큰, Bearer 비밀값, 개인 키 블록
- `@example.com` 외의 개인·사내 이메일 주소
- `127.0.0.1` · `0.0.0.0` 외의 비루프백 IPv4 주소와 내부 호스트·도메인
- 실제 사용자명이 들어간 홈 경로(Unix, Windows, WSL 마운트, WSL UNC 경로)
- 런타임 상태·비밀 파일(`.state/`, `backups/`, `*.db`, `*.db-wal`, `*.db-shm`, `local.json`, `*.local.json`, `.env*`, `*.pem`, `*.key`, `*.p12`, `*.pfx`)

문서와 예시에는 플레이스홀더(`$HOME`, `~/.o-mode/local.json`, `http://127.0.0.1:47721`, `/path/to/...`, `/home/<user>/...`, `/mnt/c/Users/<username>/...`, `user@example.com`)만 쓴다.
머신별 추가 금지어는 저장소 밖 `~/.o-mode/public-denylist.txt`에 한 줄씩 적는다.

커밋·푸시 규칙:

- 커밋·푸시 전에 `omode-core check-public`을 돌려 **0 findings**를 확인한다.
- 커밋 작성자와 커미터에는 개인 이메일 대신 GitHub noreply 주소(`GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`, `GIT_COMMITTER_NAME`, `GIT_COMMITTER_EMAIL`)를 쓴다.

## 5. 표준 빌드 · 테스트 · 검증 명령

WSL 메모리 제한 환경에서는 `CARGO_BUILD_JOBS=2`로 낮춰 OOM을 막는다. 일반 환경에서는 `CARGO_BUILD_JOBS=4`를 기본으로 쓴다.

```bash
# 빌드
CARGO_BUILD_JOBS=4 cargo build --release --workspace

# 단위·통합 테스트
CARGO_BUILD_JOBS=4 cargo test --workspace

# 린트 (경고 0건)
CARGO_BUILD_JOBS=4 cargo clippy --workspace --all-targets -- -D warnings

# Public 보안 스캔 (0 findings 필수)
CARGO_BUILD_JOBS=4 cargo run --bin omode-core -- check-public
```

Docker 허브 기동과 헬스체크:

```bash
docker compose -f hub/compose.yml up -d --build
curl -fsS http://127.0.0.1:47721/api/v1/health
```
