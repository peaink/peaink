#!/usr/bin/env bun
/**
 * release/notes.ts: the GitHub release's body for one version, printed to stdout: the narrative and bullets the release
 * pull request added (release/notes/v<version>.md, required by release/check.ts notes), the version's section of
 * CHANGELOG.md (release-plz's, from the conventional commits), and how to verify a download.
 *
 *   bun release/notes.ts <X.Y.Z>
 */
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { BRAND } from "../tool/lib/brand";
import { notesProblem } from "./check";

const ROOT = join(import.meta.dir, "..");

/** The `## [X.Y.Z]` section of a Keep a Changelog file, without its heading; empty when absent. */
export function changelogSection(text: string, version: string): string {
  const lines = text.split("\n");
  const start = lines.findIndex((l) => new RegExp(`^## \\[?${version.replaceAll(".", "\\.")}\\]?[ (]`).test(l) || l === `## [${version}]`);
  if (start < 0) return "";
  const end = lines.findIndex((l, i) => i > start && /^## /.test(l));
  return lines.slice(start + 1, end < 0 ? undefined : end).join("\n").trim();
}

export function body(root: string, version: string): string {
  const problem = notesProblem(root, version);
  if (problem) throw new Error(problem);
  const narrative = readFileSync(join(root, "release", "notes", `v${version}.md`), "utf8").trim();
  const log = existsSync(join(root, "CHANGELOG.md")) ? changelogSection(readFileSync(join(root, "CHANGELOG.md"), "utf8"), version) : "";
  const repo = `${BRAND.github_org}/${BRAND.github_repo}`;
  return [
    narrative,
    log ? `### Changes\n\n${log}` : "",
    `### Verifying a download\n\nEvery file here carries a build attestation made by this repository's release workflow, and \`SHA256SUMS\` lists every file's checksum.\n\n\`\`\`sh\ngh attestation verify <file> --repo ${repo}\nsha256sum -c SHA256SUMS --ignore-missing\n\`\`\`\n\nThe Mac app is signed with ${BRAND.display_name}'s own certificate (\`mac-codesign.pem\` in \`release/keys/\`), not yet notarised by Apple: open it once, then allow it in System Settings, Privacy & Security, Open Anyway. The Linux repository's key is \`release/keys/repository.asc\`.`,
  ].filter(Boolean).join("\n\n") + "\n";
}

if (import.meta.main) {
  const [version] = process.argv.slice(2);
  if (!version || !/^\d+\.\d+\.\d+$/.test(version)) {
    console.error("usage: bun release/notes.ts <X.Y.Z>");
    process.exit(64);
  }
  try {
    process.stdout.write(body(ROOT, version));
  } catch (e) {
    console.error(`release/notes: ${(e as Error).message}`);
    process.exit(1);
  }
}
