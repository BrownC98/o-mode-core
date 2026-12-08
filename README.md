# o-mode-core

Herdr · Paseo · Loom · Orca 4개 도구에서 o-mode 정적 정책과 동적 업무 상태를 한 정본(SSOT)으로 통합한다.

Unified Single Source of Truth (SSOT) for o-mode static policy, cross-tool sync adapters, and the Dockerized runtime hub across Herdr, Paseo, Loom, and Orca.

## 아키텍처 / Architecture

1. **Layer A — 정적 정책 정본 (`policy/`, `roles/`)**
   - 직무 8종(`policy/roles.json`, `roles/*.md`), baton 규칙(`policy/baton.json`), 프로그램 정의(`policy/programs.json`)를 단일 정본으로 관리한다.
   - 불변 규칙:
     - `cursor` CLI는 쓰지 않고 `grok`(Grok Build CLI)으로 치환한다.
     - Grok 모델은 `designer`만 `claude-opus-5-5` · `medium`, 그 밖의 모든 Grok 실행은 `gemini-4-neon` · `high`로 고정한다.
   - 머신별 경로와 내부 모델 오버라이드는 저장소 밖 `~/.o-mode/local.json`에만 둔다.
2. **어댑터 투영 (`adapters/`, `bin/omode-sync.mjs`)**
   - `herdr`, `paseo`, `loom`, `orca`로 단방향 투영한다.
   - 변경 전 기존 파일과 SQLite 설정을 `~/.o-mode/backups/<timestamp>/`에 자동 백업한다.
3. **Layer B — Docker 허브 골격 (`hub/`, 2단계 예정)**
   - WSL Docker Engine에서 `hub/compose.yml`로 실행한다.
   - SQLite WAL 데이터는 ext4 Named Volume(`omode_hub_data:/data`)에 두고 `127.0.0.1:47721`로만 바인딩한다.

## 사용법 / Usage

요구 환경: Node.js 24 이상 (`node:sqlite`, `node:test` 내장 기능 사용, 외부 npm 의존성 없음).

```bash
# 1. 머신별 로컬 설정 준비 (Git 추적 대상 아님)
mkdir -p ~/.o-mode
cp policy/local.example.json ~/.o-mode/local.json
# ~/.o-mode/local.json 에 각 도구 로컬 경로와 오버라이드를 적는다.

# 2. 변경 미리보기 (파일 수정 없음)
node bin/omode-sync.mjs --dry-run

# 3. 4개 도구에 정책 투영 (기존 파일 자동 백업)
node bin/omode-sync.mjs --apply

# 4. 드리프트 0건 검증
node bin/omode-sync.mjs --check
```

## 테스트 및 Public 보안 검사 / Tests & Public Safety Check

```bash
npm test
npm run check:public
```

`scripts/check-public-safe.mjs`는 API 키·토큰·개인 이메일·비루프백 IP·개인 홈 경로·`.state/`·`*.db`·`local.json` 노출 여부를 검사한다. 머신별 추가 금지어가 필요하면 `~/.o-mode/public-denylist.txt`(저장소 밖)에 한 줄씩 적는다.
