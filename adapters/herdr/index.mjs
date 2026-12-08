import fs from "node:fs";
import path from "node:path";
import { expandHome, normalizeProgram, planFileWrite, readJson, renderRoleFrontmatter } from "../../lib/policy.mjs";

export function planHerdr(policy, targetConfig = {}) {
  if (targetConfig.enabled === false) return [];
  const ops = [];

  if (targetConfig.rolesDir) {
    const rolesDir = expandHome(targetConfig.rolesDir);
    const overrides = targetConfig.roleOverrides || {};
    for (const baseRole of policy.roles) {
      const role = { ...baseRole, ...(overrides[baseRole.key] || {}) };
      role.program = normalizeProgram(role.program);
      const filePath = path.join(rolesDir, `${role.key}.md`);
      ops.push(planFileWrite("herdr", filePath, renderRoleFrontmatter(role), `herdr role ${role.key}`));
    }
  }

  if (targetConfig.programsJson) {
    const progPath = expandHome(targetConfig.programsJson);
    if (fs.existsSync(progPath)) {
      const current = readJson(progPath);
      const next = structuredClone(current);
      const programs = next.programs || {};
      if (programs.grok && Array.isArray(programs.grok.run) && programs.cursor) {
        programs.cursor = {
          ...programs.cursor,
          name: programs.cursor.name || "Grok Build (cursor)",
          icon: programs.grok.icon || programs.cursor.icon,
          run: [...programs.grok.run],
        };
      }
      next.programs = programs;
      ops.push(planFileWrite("herdr", progPath, `${JSON.stringify(next, null, 2)}\n`, "herdr programs.json (cursor→grok)"));
    }
  }

  return ops;
}
