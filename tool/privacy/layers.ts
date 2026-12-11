/**
 * layers.ts -- the privacy check's layers that need nothing but this folder and the scanners: anyone can run them.
 * check.ts runs them over a tree, the index or a commit; the maintainers' export gate runs the same functions and adds
 * its own layers, which read registries that are never published.
 *
 *   file-type       text only: a .gz is decompressed and screened as text; any other binary, a symlink, or a file
 *                   that is not UTF-8 is a finding
 *   template        default-deny over the shipped examples and the test fixtures (templates.ts)
 *   exact-match     maintainers only: hashes of their real local customization files (exact.ts)
 *   detect-secrets  over the template files, against a committed baseline that must stay empty
 *   gitleaks        `gitleaks dir` with gitleaks.toml; inline gitleaks:allow and .gitleaksignore files are ignored
 *   trufflehog      `trufflehog filesystem` with verification OFF (a verified scan would send a candidate credential
 *                   to its vendor); inline trufflehog:ignore tags are ignored
 *
 * Every layer fails closed: one that cannot run (a missing tool, an unreadable list, output it cannot parse) is an
 * error, never "nothing found". Nothing here prints a value: findings carry the match masked (finding.ts).
 */
import { mkdtempSync, readdirSync, lstatSync, readFileSync, writeFileSync, mkdirSync, rmSync } from "node:fs";
import { join, relative, dirname, resolve } from "node:path";
import { tmpdir } from "node:os";
import { gunzipSync } from "node:zlib";
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import { mask, type Finding } from "./finding.ts";
import { checkTemplate, templateCtx, matchGlob, type Ctx, type TemplatePolicy } from "./templates.ts";
import { buildExactIndex, type ExactPolicy } from "./exact.ts";

export const POLICY = join(import.meta.dir, "policy.toml");
/** The name a commit message takes inside the screened view (never a path in a checked tree). */
export const COMMIT_MESSAGE_VIEW = "COMMIT_MESSAGE.privacy-check";

export interface Scanners {
  gitleaks: string;
  trufflehog: string;
  gitleaks_config: string;
  trufflehog_config: string;
  detect_secrets: string[];
  detect_secrets_baseline: string;
}
/** What policy.toml holds: the scanners, the template layer, and the exact-match layer's rules (never its sources). */
export interface PublicPolicy {
  schema: number;
  scanners: Scanners;
  templates: TemplatePolicy;
  exact: Omit<ExactPolicy, "sources" | "optional_sources">;
}
export type LayerResult = { layer: string; status: "pass" | "fail" | "error" | "skipped"; findings: number; detail?: string };
export type Layer = { res: LayerResult; findings: Finding[] };

/** policy.toml with every path made absolute from the policy file's own folder. */
export function loadPublicPolicy(path = POLICY): PublicPolicy {
  const p = Bun.TOML.parse(readFileSync(path, "utf8")) as PublicPolicy;
  if (p.schema !== 1 || !p.scanners || !p.templates || !p.exact) throw new Error(`${path}: want schema = 1, [scanners], [templates] and [exact]`);
  const at = (x: string) => resolve(dirname(path), x);
  return {
    ...p,
    scanners: { ...p.scanners, gitleaks_config: at(p.scanners.gitleaks_config), trufflehog_config: at(p.scanners.trufflehog_config), detect_secrets_baseline: at(p.scanners.detect_secrets_baseline) },
    templates: {
      ...p.templates,
      vocabulary: at(p.templates.vocabulary),
      words: at(p.templates.words),
      given_names: p.templates.given_names.map(at),
      kind: (p.templates.kind ?? []).map((k) => (k.schema ? { ...k, schema: at(k.schema) } : k)),
    },
    exact: { skip_in_folders: p.exact.skip_in_folders ?? [], reviewed: p.exact.reviewed ?? [], reviewed_lines: p.exact.reviewed_lines ?? [] },
  };
}

export function* walk(d: string): Generator<string> {
  for (const e of readdirSync(d).toSorted()) {
    const p = join(d, e);
    if (lstatSync(p).isDirectory()) yield* walk(p);
    else yield p;
  }
}

const UTF8 = new TextDecoder("utf-8", { fatal: true });
/** Text means no NUL byte and valid UTF-8. */
function isText(b: Buffer): boolean {
  if (b.includes(0)) return false;
  try {
    UTF8.decode(b);
    return true;
  } catch {
    return false;
  }
}

export const lineSha = (text: string) => createHash("sha256").update(text).digest("hex");

/** The file-type layer, and the view every later layer reads: text files as they are, each .gz decompressed beside
 * its name, and the commit message under COMMIT_MESSAGE_VIEW. */
export function buildView(dir: string, view: string, commitMessage: string | undefined): { files: number; bytes: number; layer: Layer } {
  const findings: Finding[] = [];
  let files = 0, bytes = 0;
  const put = (rel: string, text: string) => {
    mkdirSync(dirname(join(view, rel)), { recursive: true });
    writeFileSync(join(view, rel), text);
  };
  for (const f of walk(dir)) {
    const rel = relative(dir, f);
    const st = lstatSync(f);
    files++;
    if (st.isSymbolicLink() || !st.isFile()) {
      findings.push({ layer: "file-type", file: rel, line: 0, cls: st.isSymbolicLink() ? "symlink" : "not a regular file", masked: "-" });
      continue;
    }
    const buf = readFileSync(f);
    bytes += buf.length;
    if (rel.endsWith(".gz")) {
      let inner: Buffer;
      try {
        inner = gunzipSync(buf);
      } catch {
        findings.push({ layer: "file-type", file: rel, line: 0, cls: "unreadable archive", masked: "-" });
        continue;
      }
      if (!isText(inner)) findings.push({ layer: "file-type", file: rel, line: 0, cls: "binary inside archive", masked: "-" });
      else put(`${rel}.decompressed`, inner.toString("utf8"));
      continue;
    }
    if (!isText(buf)) {
      findings.push({ layer: "file-type", file: rel, line: 0, cls: buf.includes(0) ? "binary file" : "not UTF-8", masked: "-" });
      continue;
    }
    put(rel, buf.toString("utf8"));
  }
  if (commitMessage !== undefined) put(COMMIT_MESSAGE_VIEW, commitMessage);
  return { files, bytes, layer: { res: { layer: "file-type", status: findings.length ? "fail" : "pass", findings: findings.length }, findings } };
}

const run = (cmd: string, args: string[], cwd?: string) => spawnSync(cmd, args, { encoding: "utf8", cwd, maxBuffer: 256 * 1024 * 1024 });
const missing = (r: ReturnType<typeof run>) => r.error && (r.error as NodeJS.ErrnoException).code === "ENOENT";
const errorLayer = (layer: string, detail: string): Layer => ({ res: { layer, status: "error", findings: 0, detail }, findings: [] });
const isTemplate = (pol: TemplatePolicy, rel: string) => rel !== COMMIT_MESSAGE_VIEW && pol.globs.some((g) => matchGlob(g, rel.replace(/\.decompressed$/, "")));

/** The template layer over the files under the template globs (a .gz's text included). */
export function templateLayer(pol: TemplatePolicy, view: string, ctx: Ctx | undefined, ctxError: string): Layer {
  if (!ctx) return { res: { layer: "template", status: "error", findings: 0, detail: ctxError }, findings: [] };
  const findings: Finding[] = [];
  let files = 0;
  try {
    for (const f of walk(view)) {
      const rel = relative(view, f);
      if (!isTemplate(pol, rel)) continue;
      files++;
      findings.push(...checkTemplate(rel, readFileSync(f, "utf8"), pol, ctx));
    }
  } catch (e) {
    return { res: { layer: "template", status: "error", findings: 0, detail: (e as Error).message }, findings: [] };
  }
  const detail = `${files} template file(s), ${ctx.vocab.entries.length} reviewed vocabulary entries`;
  return { res: { layer: "template", status: findings.length ? "fail" : "pass", findings: findings.length, detail }, findings };
}

/** The exact-match layer: hashes of real local customization files, built in memory for this run only. */
export function exactLayer(pol: ExactPolicy, view: string, ctx: Ctx | undefined): Layer {
  if (!ctx) return { res: { layer: "exact-match", status: "error", findings: 0, detail: "the word lists could not be read" }, findings: [] };
  let idx: ReturnType<typeof buildExactIndex>;
  try {
    idx = buildExactIndex(pol, ctx.words, ctx.vocab);
  } catch (e) {
    return { res: { layer: "exact-match", status: "error", findings: 0, detail: (e as Error).message }, findings: [] };
  }
  const findings: Finding[] = [];
  const reviewed = pol.reviewed ?? [];
  const lineRows = pol.reviewed_lines ?? [];
  const used = new Set<(typeof lineRows)[number]>();
  let skipped = 0, lapsed = 0;
  for (const f of walk(view)) {
    const rel = relative(view, f);
    const text = readFileSync(f, "utf8");
    const row = reviewed.find((r) => r.path === rel);
    if (row && lineSha(text) === row.sha256) {
      skipped++;
      continue;
    }
    if (row) lapsed++;
    const lines = text.split("\n");
    for (const f of idx.scan(rel, text)) {
      const sha = lineSha(lines[f.line - 1] ?? "");
      const ok = lineRows.find((r) => r.path === rel && r.line_sha256 === sha);
      if (ok) used.add(ok);
      else findings.push(f);
    }
  }
  const s = idx.stats;
  const gone = lineRows.length - used.size;
  const detail = `${s.files} local file(s): ${s.words} words, ${s.names} first names, ${s.values} values, ${s.phrases} phrases (salted, in memory only); ${skipped} reviewed file(s) passed${lapsed ? `, ${lapsed} reviewed file(s) changed since review and screened` : ""}${used.size ? `, ${used.size} reviewed line(s) passed` : ""}${gone ? `, ${gone} reviewed line(s) matched nothing (remove them from policy.toml)` : ""}`;
  return { res: { layer: "exact-match", status: findings.length ? "fail" : "pass", findings: findings.length, detail }, findings };
}

/** detect-secrets over the template files, against a committed baseline that must stay empty. */
export function detectSecretsLayer(sc: Scanners, tpl: TemplatePolicy, view: string): Layer {
  let baseline: { results?: Record<string, unknown[]> };
  try {
    baseline = JSON.parse(readFileSync(sc.detect_secrets_baseline, "utf8"));
  } catch {
    return errorLayer("detect-secrets", "the templates' baseline is unreadable");
  }
  if (!baseline.results || Object.keys(baseline.results).length) return errorLayer("detect-secrets", "the templates' baseline must stay empty: a secret in a template is never accepted");
  const files = [...walk(view)].map((f) => relative(view, f)).filter((rel) => isTemplate(tpl, rel));
  if (!files.length) return { res: { layer: "detect-secrets", status: "pass", findings: 0, detail: "0 template files" }, findings: [] };
  const [cmd, ...pre] = sc.detect_secrets;
  // The one fake key a template may hold is the only secret-shaped value detect-secrets is told to pass.
  const fake = `^${tpl.fake_key.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}$`;
  const r = run(cmd, [...pre, "scan", "--exclude-secrets", fake, ...files], view);
  if (missing(r)) return errorLayer("detect-secrets", `${cmd} not found`);
  if (r.status !== 0) return errorLayer("detect-secrets", `exit ${r.status}: ${(r.stderr || "").trim().split("\n").pop()}`);
  let out: { results?: Record<string, { type: string; line_number: number }[]> };
  try {
    out = JSON.parse(r.stdout);
  } catch {
    return errorLayer("detect-secrets", "no readable report");
  }
  if (!out.results) return errorLayer("detect-secrets", "report without results");
  const findings = Object.entries(out.results).flatMap(([file, rows]) => rows.map((x) => ({ layer: "detect-secrets", file, line: x.line_number, cls: x.type, masked: "REDACTED" })));
  return { res: { layer: "detect-secrets", status: findings.length ? "fail" : "pass", findings: findings.length, detail: `${files.length} template file(s)` }, findings };
}

/** gitleaks, inline allows and ignore files switched off. */
export function gitleaksLayer(sc: Scanners, view: string): Layer {
  const scratch = mkdtempSync(join(tmpdir(), "privacy-gitleaks-"));
  try {
    const report = join(scratch, "report.json");
    const r = run(sc.gitleaks, ["dir", view, "--config", sc.gitleaks_config, "--report-format", "json", "--report-path", report, "--redact", "--no-banner", "--ignore-gitleaks-allow", "--gitleaks-ignore-path", scratch, "--exit-code", "1", "--log-level", "error"]);
    if (missing(r)) return errorLayer("gitleaks", `${sc.gitleaks} not found`);
    if (r.status !== 0 && r.status !== 1) return errorLayer("gitleaks", `exit ${r.status}: ${r.stderr.trim().split("\n").pop()}`);
    let rows: { File: string; StartLine: number; RuleID: string }[];
    try {
      rows = JSON.parse(readFileSync(report, "utf8"));
    } catch {
      return errorLayer("gitleaks", "no readable report");
    }
    if ((r.status === 1) !== rows.length > 0) return errorLayer("gitleaks", "exit code and report disagree");
    const findings = rows.map((x) => ({ layer: "gitleaks", file: relative(view, resolve(view, x.File)), line: x.StartLine, cls: x.RuleID, masked: "REDACTED" }));
    return { res: { layer: "gitleaks", status: findings.length ? "fail" : "pass", findings: findings.length }, findings };
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
}

/** trufflehog, verification off, inline ignore tags ignored. */
export function trufflehogLayer(sc: Scanners, view: string): Layer {
  const r = run(sc.trufflehog, ["filesystem", view, "--config", sc.trufflehog_config, "--no-verification", "--json", "--no-update", "--fail", "--no-ignore-tag", "--fail-on-scan-errors"]);
  if (missing(r)) return errorLayer("trufflehog", `${sc.trufflehog} not found`);
  if (r.status !== 0 && r.status !== 183) return errorLayer("trufflehog", `exit ${r.status}: ${r.stderr.trim().split("\n").pop()}`);
  const findings: Finding[] = [];
  for (const l of r.stdout.split("\n")) {
    if (!l.startsWith("{")) continue;
    try {
      const j = JSON.parse(l);
      const fs = j.SourceMetadata?.Data?.Filesystem;
      if (!fs) continue;
      findings.push({ layer: "trufflehog", file: relative(view, resolve(view, fs.file)), line: fs.line ?? 0, cls: j.DetectorName ?? "secret", masked: j.Raw ? mask(String(j.Raw)) : "-" });
    } catch {
      return errorLayer("trufflehog", "unparsable output line");
    }
  }
  if ((r.status === 183) !== findings.length > 0) return errorLayer("trufflehog", "exit code and results disagree");
  return { res: { layer: "trufflehog", status: findings.length ? "fail" : "pass", findings: findings.length }, findings };
}

/** The template context once per run; an error is reported by the layers that need it. */
export function loadCtx(pol: TemplatePolicy): { ctx?: Ctx; error: string } {
  try {
    return { ctx: templateCtx(pol), error: "" };
  } catch (e) {
    return { error: (e as Error).message };
  }
}
