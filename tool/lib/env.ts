// env.ts -- the project's environment variables: every one is named DICTATION_X (brand.toml [identity] env_prefix, the
// neutral name that never changes, owner 2026-11-30), and every script reads them through envVar. The TypeScript half
// of the core's env.rs. The rename's earlier names (VANSPEAK_X, INKWIRE_X) were read as aliases until its cleanup
// (item 80, 2026-12-22) and are not read any more.
import { IDENTITY } from "./brand";

/** The project's one prefix (a list, so callers test a name against every prefix the project has). */
export const PREFIXES = [IDENTITY.env_prefix] as const;
export const NEW_PREFIX = PREFIXES[0];

/** The names `name` is read under: itself alone. */
export function envNames(name: string): string[] {
  return [name];
}

/** The value of `name` (even empty), else undefined. */
export function envVar(name: string, env: Record<string, string | undefined> = process.env): string | undefined {
  return env[name];
}
