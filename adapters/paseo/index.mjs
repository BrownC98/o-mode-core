import fs from "node:fs";
import path from "node:path";
import { expandHome, normalizeProgram, planFileWrite, readJson, renderRoleFrontmatter } from "../../lib/policy.mjs";

const PROFILE_FIELDS = ["id", "name", "provider", "model", "modeId", "thinkingOptionId", "options"];

function pickProfile(profile) {
  const out = {};
  for (const field of PROFILE_FIELDS) {
    if (profile[field] !== undefined && profile[field] !== null && profile[field] !== "") {
      out[field] = profile[field];
    }
  }
  return out;
}

function buildProfiles(policy, existingProfiles, roleOverrides = {}) {
  const byName = new Map((existingProfiles || []).map((p) => [p.name, p]));
  return policy.roles.map((role) => {
    const existing = byName.get(role.name);
    const override = roleOverrides[role.key] || {};
    const provider = normalizeProgram(override.provider ?? role.program);
    const model = override.model !== undefined ? override.model : role.model;
    const modeId = override.modeId ?? role.paseo?.modeId ?? (provider === "grok" ? "agent" : provider === "codex" ? "full-access" : "bypassPermissions");
    const thinkingOptionId = override.thinkingOptionId ?? role.effort ?? undefined;
    const options = override.options ?? (role.paseo?.options && Object.keys(role.paseo.options).length ? role.paseo.options : undefined);
    const ids = existing?.ids ?? { WIN: `role-${role.key}`, WSL: `role-${role.key}` };

    const entry = {
      name: role.name,
      provider,
      ...(model ? { model } : {}),
      ...(modeId ? { modeId } : {}),
      ...(thinkingOptionId ? { thinkingOptionId } : {}),
      ...(options ? { options } : {}),
      ids,
      ...(override.modelWSL ? { modelWSL: override.modelWSL } : existing?.modelWSL ? { modelWSL: existing.modelWSL } : {}),
    };
    return entry;
  });
}

function buildHostProfiles(profiles, host, existingDaemonProfiles, batonPolicy) {
  const existingByName = new Map((existingDaemonProfiles || []).map((p) => [p.name, p]));
  const result = profiles.map((p) => {
    const existing = existingByName.get(p.name);
    const id = existing?.id || p.ids?.[host] || `role-${p.name}`;
    const model = host === "WSL" && p.modelWSL ? p.modelWSL : p.model;
    return {
      ...pickProfile({
        id,
        name: p.name,
        provider: p.provider,
        model,
        modeId: p.modeId,
        thinkingOptionId: p.thinkingOptionId,
        options: p.options,
      }),
      notes: existing?.notes ?? "",
    };
  });

  const targetProfileName = batonPolicy.targetProfile || "Grok Build";
  if (!result.some((p) => p.name === targetProfileName && p.provider === batonPolicy.targetProvider)) {
    const existingTarget = existingByName.get(targetProfileName);
    result.push({
      id: existingTarget?.id || "profile-grok-build",
      name: targetProfileName,
      provider: batonPolicy.targetProvider,
      model: batonPolicy.defaultModel,
      modeId: "agent",
      thinkingOptionId: batonPolicy.defaultEffort,
      options: { auto_accept: true },
      notes: existingTarget?.notes ?? "",
    });
  }
  return result;
}

export function planPaseo(policy, targetConfig = {}) {
  if (targetConfig.enabled === false) return [];
  const ops = [];
  const roleOverrides = targetConfig.roleOverrides || {};
  const pluginDir = targetConfig.pluginDir ? expandHome(targetConfig.pluginDir) : null;

  let existingProfiles = [];
  let existingBaton = {};
  if (pluginDir) {
    const profilesPath = path.join(pluginDir, "docs", "roles", "profiles.json");
    if (fs.existsSync(profilesPath)) existingProfiles = readJson(profilesPath);
    const batonPath = path.join(pluginDir, "docs", "roles", "baton-switch.json");
    if (fs.existsSync(batonPath)) existingBaton = readJson(batonPath);
  }

  const profiles = buildProfiles(policy, existingProfiles, roleOverrides);
  const batonValues = {
    table: policy.baton.table,
    targetProvider: policy.baton.targetProvider,
    targetProfile: policy.baton.targetProfile,
    legacyDrainProviders: policy.baton.legacyDrainProviders,
    switchTemplate: existingBaton.switchTemplate || policy.baton.switchTemplate,
    skip: existingBaton.skip || [],
    retryMinutes: policy.baton.retryMinutes,
    fallbackHours: policy.baton.fallbackHours,
  };

  if (pluginDir) {
    const profilesPath = path.join(pluginDir, "docs", "roles", "profiles.json");
    ops.push(planFileWrite("paseo", profilesPath, `${JSON.stringify(profiles, null, 2)}\n`, "paseo docs/roles/profiles.json"));

    const batonPath = path.join(pluginDir, "docs", "roles", "baton-switch.json");
    ops.push(planFileWrite("paseo", batonPath, `${JSON.stringify(batonValues, null, 2)}\n`, "paseo docs/roles/baton-switch.json"));

    const rolesDir = path.join(pluginDir, "agent", "roles");
    for (const baseRole of policy.roles) {
      const override = roleOverrides[baseRole.key] || {};
      const role = {
        ...baseRole,
        program: normalizeProgram(override.provider ?? override.program ?? baseRole.program),
        model: override.model !== undefined ? override.model : baseRole.model,
        effort: override.thinkingOptionId ?? override.effort ?? baseRole.effort,
      };
      ops.push(planFileWrite("paseo", path.join(rolesDir, `${role.key}.md`), renderRoleFrontmatter(role), `paseo agent/roles/${role.key}.md`));
    }
  }

  for (const cfg of targetConfig.configs || []) {
    const cfgPath = expandHome(cfg.configPath);
    if (!fs.existsSync(cfgPath)) continue;
    const host = cfg.host === "WIN" ? "WIN" : "WSL";
    const current = readJson(cfgPath);
    const next = structuredClone(current);

    if (!next.agents) next.agents = {};
    if (!next.agents.providers) next.agents.providers = {};
    if (cfg.grokCommand && Array.isArray(cfg.grokCommand)) {
      next.agents.providers.grok = {
        extends: "acp",
        label: "Grok Build",
        description: "Grok Build CLI (ACP: grok agent stdio)",
        command: [...cfg.grokCommand],
        env: next.agents.providers.grok?.env || {},
      };
    }

    if (!next.daemon) next.daemon = {};
    next.daemon.agentProfiles = buildHostProfiles(profiles, host, next.daemon.agentProfiles, policy.baton);
    ops.push(planFileWrite("paseo", cfgPath, `${JSON.stringify(next, null, 2)}\n`, `paseo ${host} config.json`));

    const switchSettingsPath = path.join(path.dirname(cfgPath), "plugin-settings", "baton", "switch.json");
    ops.push(
      planFileWrite(
        "paseo",
        switchSettingsPath,
        `${JSON.stringify({ version: 1, values: batonValues }, null, 2)}\n`,
        `paseo ${host} plugin-settings/baton/switch.json`,
      ),
    );
  }

  return ops;
}
