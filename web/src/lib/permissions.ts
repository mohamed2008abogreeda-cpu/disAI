import type { MeResponse, Scope } from "../types.ts";

export function scopeMatches(granted: Scope, requested: Scope): boolean {
  if (granted.type === "global") return true;
  if (granted.type !== requested.type) return false;
  return "id" in granted && "id" in requested && granted.id === requested.id;
}

export function hasPermission(
  me: MeResponse | null,
  permission: string,
  requestedScope: Scope = { type: "global" },
): boolean {
  if (!me) return false;
  if (me.account.is_owner) return true;
  return me.grants.some(
    (g) => g.permission === permission && scopeMatches(g.scope, requestedScope),
  );
}

export function hasAnyScopePermission(me: MeResponse | null, permission: string): boolean {
  if (!me) return false;
  if (me.account.is_owner) return true;
  return me.grants.some((g) => g.permission === permission);
}

export type PageId =
  | "overview"
  | "bots"
  | "personas"
  | "memory"
  | "logs"
  | "settings"
  | "security";

export function canAccessPage(me: MeResponse | null, page: PageId): boolean {
  if (!me) return false;
  switch (page) {
    case "overview":
    case "security":
      return true;
    case "bots":
      return hasAnyScopePermission(me, "bot.view");
    case "personas":
      return hasAnyScopePermission(me, "persona.view");
    case "memory":
      return (
        (hasAnyScopePermission(me, "memory.review") &&
          hasAnyScopePermission(me, "logs.conversations")) ||
        hasAnyScopePermission(me, "memory.archive.restore") ||
        hasAnyScopePermission(me, "settings.edit:memory")
      );
    case "logs":
      return (
        hasAnyScopePermission(me, "logs.conversations") ||
        hasAnyScopePermission(me, "logs.stats") ||
        hasAnyScopePermission(me, "logs.errors")
      );
    case "settings":
      return true;
  }
}
