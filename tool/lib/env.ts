// env.ts -- environment variables across the renames: every variable has one name per era, DICTATION_X (the neutral
// name, brand.toml [identity] env_prefix, owner 2026-11-30), VANSPEAK_X and INKWIRE_X, and the newest one set wins.
// The TypeScript half of the core's env.rs and tool/lib/env.sh; every script reads these variables through envVar.
// The older names go at the cleanup release (the rename plan's PR 10).
import { IDENTITY } from "./brand";

/** The prefixes, newest first. */
export const PREFIXES = [IDENTITY.env_prefix, "VANSPEAK_", "INKWIRE_"] as const;
export const NEW_PREFIX = PREFIXES[0];

/** The names of `name`, newest first; a name with none of the prefixes is itself alone. */
export function envNames(name: string): string[] {
  const p = PREFIXES.find((x) => name.startsWith(x));
  if (!p) return [name];
  const rest = name.slice(p.length);
  return PREFIXES.map((x) => x + rest);
}

/** The value of `name` under the newest prefix that is set (even empty), else undefined. */
export function envVar(name: string, env: Record<string, string | undefined> = process.env): string | undefined {
  for (const n of envNames(name)) {
    if (env[n] !== undefined) return env[n];
  }
  return undefined;
}
