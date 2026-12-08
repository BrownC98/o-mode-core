import fs from "node:fs";
import os from "node:os";
import path from "node:path";

export const GROK_DESIGNER_MODEL = "claude-opus-5-5";
export const GROK_DESIGNER_EFFORT = "medium";
export const GROK_DEFAULT_MODEL = "gemini-4-neon";
export const GROK_DEFAULT_EFFORT = "high";

export function expandHome(inputPath) {
  if (!inputPath || typeof inputPath !== "string") return inputPath;
  if (inputPath === "~") return os.homedir();
  if (inputPath.startsWith("~/") || inputPath.startsWith("~\\")) {
    return path.join(os.homedir(), inputPath.slice(2));
  }
  return inputPath;
}

export function normalizeProgram(program) {
  const value = String(program ?? "").trim().toLowerCase();
  if (value === "cursor") return "grok";
  return value;
}

export function readJson(filePath) {
  return JSON.parse(fs.readFileSync(filePath, "utf8"));
}

export function loadLocalConfig(configPath) {
  const resolved = expandHome(configPath || path.join(os.homedir(), ".o-mode", "local.json"));
  if (!fs.existsSync(resolved)) {
    throw new Error(`Local config not found: ${resolved} (copy policy/local.example.json to ~/.o-mode/local.json)`);
  }
  return { path: resolved, data: readJson(resolved) };
}

export function validatePolicy(policy) {
  const errors = [];
  if (!Array.isArray(policy.roles) || policy.roles.length === 0) {
    errors.push("policy.roles must be a non-empty array");
  }
  const seenKeys = new Set();
  for (const role of policy.roles || []) {
    if (!role.key || !/^[a-z][a-z0-9-]{0,31}$/.test(role.key)) {
      errors.push(`invalid role key: ${role.key}`);
    }
    if (seenKeys.has(role.key)) errors.push(`duplicate role key: ${role.key}`);
    seenKeys.add(role.key);

    if (role.program === "cursor") {
      errors.push(`role ${role.key}: program "cursor" is forbidden (must be "grok")`);
    }
    if (role.program === "grok") {
      if (role.key === "designer") {
        if (role.model !== GROK_DESIGNER_MODEL || role.effort !== GROK_DESIGNER_EFFORT) {
          errors.push(`role designer: Grok designer must be ${GROK_DESIGNER_MODEL}/${GROK_DESIGNER_EFFORT}, got ${role.model}/${role.effort}`);
        }
      } else {
        if (role.model !== GROK_DEFAULT_MODEL || role.effort !== GROK_DEFAULT_EFFORT) {
          errors.push(`role ${role.key}: non-designer Grok role must be ${GROK_DEFAULT_MODEL}/${GROK_DEFAULT_EFFORT}, got ${role.model}/${role.effort}`);
        }
      }
    }
  }

  if (policy.baton) {
    if (policy.baton.targetProvider === "cursor") {
      errors.push("baton.targetProvider must not be cursor");
    }
    if (policy.baton.targetProvider !== "grok") {
      errors.push(`baton.targetProvider must be grok, got ${policy.baton.targetProvider}`);
    }
    if (policy.baton.defaultModel !== GROK_DEFAULT_MODEL || policy.baton.defaultEffort !== GROK_DEFAULT_EFFORT) {
      errors.push(`baton default Grok model/effort must be ${GROK_DEFAULT_MODEL}/${GROK_DEFAULT_EFFORT}`);
    }
  }

  if (errors.length > 0) {
    throw new Error(`Policy invariant violation:\n- ${errors.join("\n- ")}`);
  }
  return true;
}

export function loadPolicy(repoRoot, localConfig = {}) {
  const rolesDoc = readJson(path.join(repoRoot, "policy", "roles.json"));
  const batonDoc = readJson(path.join(repoRoot, "policy", "baton.json"));
  const programsDoc = readJson(path.join(repoRoot, "policy", "programs.json"));

  const roleOverrides = localConfig.roleOverrides || {};
  const roleFilesDir = localConfig.roleFilesDir ? expandHome(localConfig.roleFilesDir) : null;

  const roles = rolesDoc.roles.map((baseRole) => {
    const override = roleOverrides[baseRole.key] || {};
    const merged = {
      ...baseRole,
      ...override,
      paseo: { ...(baseRole.paseo || {}), ...(override.paseo || {}) },
    };
    merged.program = normalizeProgram(merged.program);

    const localBodyPath = roleFilesDir ? path.join(roleFilesDir, `${merged.key}.md`) : null;
    const defaultBodyPath = path.join(repoRoot, "roles", `${merged.key}.md`);
    const bodyPath = localBodyPath && fs.existsSync(localBodyPath) ? localBodyPath : defaultBodyPath;
    merged.body = fs.existsSync(bodyPath) ? fs.readFileSync(bodyPath, "utf8").replace(/\r\n/g, "\n").trim() : "";
    return merged;
  });

  const baton = {
    ...batonDoc,
    targetProvider: normalizeProgram(batonDoc.targetProvider || "grok"),
  };

  const policy = {
    roles,
    roleMap: new Map(roles.map((r) => [r.key, r])),
    baton,
    programs: programsDoc,
  };
  validatePolicy(policy);
  return policy;
}

export function renderRoleFrontmatter(role) {
  const fields = ["name", "program", "model", "effort", "fallback"];
  const header = fields
    .filter((key) => role[key] !== undefined && role[key] !== null && String(role[key]).trim() !== "")
    .map((key) => `${key}: ${role[key]}`)
    .join("\n");
  const body = String(role.body || "").replace(/\r\n/g, "\n").trim();
  return `---\n${header}\n---\n${body}\n`;
}

export function normalizeNewlines(text) {
  return String(text ?? "").replace(/\r\n/g, "\n");
}

export function planFileWrite(adapter, targetPath, nextContent, label) {
  const resolved = expandHome(targetPath);
  const exists = fs.existsSync(resolved);
  const before = exists ? fs.readFileSync(resolved, "utf8") : null;
  const normalizedNext = normalizeNewlines(nextContent);
  const changed = !exists || normalizeNewlines(before) !== normalizedNext;
  return {
    adapter,
    kind: "file",
    target: resolved,
    label,
    exists,
    changed,
    before,
    after: normalizedNext,
    apply(backupRoot) {
      if (!changed) return { backedUp: null };
      const backedUp = exists && backupRoot ? backupFile(resolved, backupRoot) : null;
      atomicWriteFile(resolved, normalizedNext);
      return { backedUp };
    },
  };
}

export function backupFile(sourcePath, backupRoot) {
  const safeRel = sourcePath.replace(/^\/+/, "").replace(/[:\\]/g, "_");
  const dest = path.join(backupRoot, safeRel);
  fs.mkdirSync(path.dirname(dest), { recursive: true });
  fs.copyFileSync(sourcePath, dest);
  return dest;
}

export function atomicWriteFile(targetPath, content) {
  fs.mkdirSync(path.dirname(targetPath), { recursive: true });
  const tmpPath = `${targetPath}.tmp.${process.pid}`;
  fs.writeFileSync(tmpPath, content, "utf8");
  try {
    fs.renameSync(tmpPath, targetPath);
  } catch {
    fs.copyFileSync(tmpPath, targetPath);
    fs.unlinkSync(tmpPath);
  }
}

export function timestampId(date = new Date()) {
  return date.toISOString().replace(/[:.]/g, "-");
}
