import fs from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { backupFile, expandHome } from "../../lib/policy.mjs";

export function buildLoomRoles(policy, includeDesigner = true) {
  const byKey = policy.roleMap;
  const toLoomRole = (name, key, defaultDuty, allowAgent = true) => {
    const role = byKey.get(key);
    return {
      name,
      duty: role?.duty || defaultDuty,
      agent: allowAgent && role?.program ? role.program : null,
      model: allowAgent && role?.model ? role.model : null,
      effort: allowAgent && role?.effort ? role.effort : null,
    };
  };

  const list = [
    toLoomRole("총괄", "lead", "범위, 배정, 사용자 승인, 노드 회수", false),
    toLoomRole("코디", "planner", "작업 하나의 조사, 설계, 목업, 워커 명세와 결과 검수", true),
  ];
  if (includeDesigner) {
    list.push(toLoomRole("디자이너", "designer", "화면·사용 흐름 설계, 목업 및 디자인 결정 문서 작성", true));
  }
  list.push(
    toLoomRole("워커", "worker-mid", "정해진 편집 범위의 구현과 검증. 다시 위임하지 않는다", true),
    toLoomRole("고위험 워커", "worker-high", "저장 형식, 인증, 동시성, 데이터 손실 경로, 여러 모듈의 계약을 바꾸는 편집 범위의 구현과 검증. 다시 위임하지 않는다", true),
    toLoomRole("검토자", "reviewer", "병합 전 브랜치 diff에서 결함을 찾고 랩터-3이 잘 적용되었는지 점검한다. 읽기 전용, 보고만 한다", true),
  );
  return list;
}

export function planLoom(policy, targetConfig = {}) {
  if (targetConfig.enabled === false || !targetConfig.dbPath) return [];
  const dbPath = expandHome(targetConfig.dbPath);
  if (!fs.existsSync(dbPath)) return [];

  const desiredRoles = buildLoomRoles(policy, targetConfig.includeDesigner !== false);
  const db = new DatabaseSync(dbPath, { readOnly: true });
  let row;
  try {
    row = db.prepare("SELECT id, value FROM settings WHERE id = 1").get();
  } finally {
    db.close();
  }
  if (!row) return [];

  const currentSettings = JSON.parse(row.value);
  const nextSettings = { ...currentSettings, roles: desiredRoles };
  const changed = JSON.stringify(currentSettings.roles ?? null) !== JSON.stringify(desiredRoles);

  return [
    {
      adapter: "loom",
      kind: "sqlite",
      target: `${dbPath}#settings[id=1].roles`,
      label: "loom.db settings.roles",
      exists: true,
      changed,
      before: currentSettings.roles ?? null,
      after: desiredRoles,
      apply(backupRoot) {
        if (!changed) return { backedUp: null };
        let backedUp = null;
        if (backupRoot) {
          backedUp = backupFile(dbPath, backupRoot);
          const snapPath = path.join(backupRoot, "loom-settings-before.json");
          fs.mkdirSync(path.dirname(snapPath), { recursive: true });
          fs.writeFileSync(snapPath, `${JSON.stringify(currentSettings, null, 2)}\n`, "utf8");
        }
        const rw = new DatabaseSync(dbPath);
        try {
          rw.exec("PRAGMA busy_timeout = 5000;");
          rw.exec("BEGIN IMMEDIATE;");
          rw.prepare("UPDATE settings SET value = ? WHERE id = 1").run(JSON.stringify(nextSettings));
          rw.exec("COMMIT;");
        } catch (err) {
          try { rw.exec("ROLLBACK;"); } catch {}
          throw err;
        } finally {
          rw.close();
        }
        return { backedUp };
      },
    },
  ];
}
