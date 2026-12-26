#!/usr/bin/env bun
/**
 * release/channels.ts — the product's install channels for one public release (decided 2026-11-29: the
 * Homebrew tap and the direct zip, winget, .deb and .rpm and the install script, signed by Sigstore
 * keyless from the public repository's own workflow; owner 2026-12-01: attestations replace that signature, and the
 * Store MSIX and the signed apt/rpm repository join). Registry: packaging/channels.toml; templates: packaging/templates/.
 * Paths are relative to this file's workspace (the folder above release/), so it runs the same from any directory.
 *
 *   render  --version X.Y.Z --out DIR [--assets DIR] [--sha256 sys.key=HEX]… [--date D] [--channel ID]… [--example]
 *                                    fill the templates into DIR/<channel>/ (writes nothing else)
 *   package --version X.Y.Z --assets DIR     the package-step channels into DIR: .deb and .rpm (nfpm, from the
 *                                    Linux tar.gz's contents) and install.sh; run before `sums`
 *   sums    --version X.Y.Z --assets DIR     write DIR/SHA256SUMS over every registered asset present
 *   publish --version X.Y.Z --assets DIR [--channel ID]… [--dry-run] [--json]
 *                                    every publish-step channel, after the release's upload: the tap pushed, the
 *                                    MSIX submitted to the Store, the apt and rpm repository synced, the release's
 *                                    assets checked (winget's zip among them: volunteer bots carry each version to
 *                                    microsoft/winget-pkgs after release/winget-first-listing.ts makes the first one,
 *                                    owner 2026-12-02). Fully automatic (I7): a channel runs while its
 *                                    `authorised` field names the owner's authorisation; one failing channel
 *                                    is reported loudly and the rest still run; exit 1 if any failed.
 *   check | list [--json] | spec
 * Exit codes: 0 ok · 1 failed (or a channel failed) · 64 usage.
 *
 * Checksums come from the release's own files; a missing one refuses to render, so a manifest never carries
 * a guessed value. --example fills empty product fields and checksums with marked values, for the gate only.
 * Every outside command goes through one `Run` function, so the tests drive publish with a fake one and
 * --dry-run prints the commands instead of running them.
 */

import { createHash } from "node:crypto";
import { BRAND, IDENTITY } from "../tool/lib/brand";
import { chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";


/** The workspace root: inkwire/ here, the repository root in the public tree. */
export const WORKSPACE = join(import.meta.dir, "..");
export const PACKAGING = "packaging";
export const REGISTRY = `${PACKAGING}/channels.toml`;
export const TEMPLATES = `${PACKAGING}/templates`;

export type Step = "package" | "publish";
export interface Channel {
  id: string;
  system: string;
  step: Step;
  templates: string[];
  authorised: string;
  how: string;
}
export interface Registry {
  product: Record<string, string>;
  tags: Record<string, string>;
  assets: Record<string, Record<string, string>>;
  channels: Channel[];
  /** [local_asr] offer: the owner's switch for the local speech engine's helper (stage 2); false unless set. */
  localAsrOffer: boolean;
}
export interface RenderInput {
  version: string;
  date: string;
  sha256: Record<string, string>; // "mac.zip" → hex
  example: boolean;
}

const STEPS: Step[] = ["package", "publish"];
const EXAMPLE_PRODUCT: Record<string, string> = {
  owner: "example-owner",
  repo: "vanspeak",
  homepage: "https://vanspeak.example",
  publisher: "Example Publisher",
  winget_id: "ExamplePublisher.Dictation",
  app_id: "com.example.dictation",
  vendor_rdns: "com.example",
  msstore_identity_name: "ExamplePublisher.Dictation",
  msstore_publisher: "CN=00000000-0000-0000-0000-000000000000",
  msstore_product_id: "9NEXAMPLE000",
};
const EXAMPLE_SHA = "0".repeat(64);

/** The [product] keys brand.toml owns (the names and identifiers); channels.toml may not set them. */
export const BRAND_PRODUCT_KEYS = ["name", "slug", "summary", "owner", "repo", "homepage", "publisher", "winget_id", "app_id", "vendor_rdns", "id_name", "tap_repo"];

/** brand.toml's names and identifiers as [product] keys: one source for the product's name. */
export function brandProduct(_root?: string): Record<string, string> {
  // brand.toml's values, as generated into tool/lib/brand.ts.
  const b = { brand: BRAND, identity: IDENTITY };
  return {
    name: b.brand.display_name,
    slug: b.brand.slug,
    summary: b.brand.summary,
    owner: b.brand.github_org,
    repo: b.brand.github_repo,
    homepage: b.brand.homepage,
    publisher: b.brand.company,
    winget_id: b.identity.winget_id,
    app_id: b.identity.rdns,
    vendor_rdns: b.identity.vendor_rdns,
    id_name: b.identity.name,
    // The public package names follow the brand's slug and organisation (owner, 2026-11-30), so a later brand
    // change renames them with no identifier moving.
    tap_repo: `${b.brand.github_org}/homebrew-tap`,
  };
}

export function loadRegistry(root: string): Registry {
  const raw = Bun.TOML.parse(readFileSync(join(root, REGISTRY), "utf8")) as any;
  for (const k of BRAND_PRODUCT_KEYS) if (raw.product?.[k] !== undefined) throw new Error(`${REGISTRY}: [product] ${k} comes from brand.toml; remove it here`);
  const channels: Channel[] = Object.entries(raw.channels ?? {}).map(([id, c]: [string, any]) => {
    if (!STEPS.includes(c.step)) throw new Error(`${REGISTRY}: channels.${id}.step must be one of ${STEPS.join(", ")}`);
    if (!raw.tags?.[c.system]) throw new Error(`${REGISTRY}: channels.${id}.system ${c.system} has no tag`);
    if (!Array.isArray(c.templates)) throw new Error(`${REGISTRY}: channels.${id}.templates must be a list`);
    for (const t of c.templates) if (!existsSync(join(root, TEMPLATES, t))) throw new Error(`${REGISTRY}: channels.${id}: template ${t} does not exist`);
    if (typeof c.how !== "string" || !c.how) throw new Error(`${REGISTRY}: channels.${id}.how missing`);
    if (c.authorised !== undefined && typeof c.authorised !== "string") throw new Error(`${REGISTRY}: channels.${id}.authorised must be a string`);
    return { id, system: c.system, step: c.step, templates: c.templates, authorised: c.authorised ?? "", how: c.how };
  });
  const product = { ...(raw.product ?? {}), ...brandProduct(root) };
  slugOf = product.slug;
  const offer = raw.local_asr?.offer ?? false;
  if (typeof offer !== "boolean") throw new Error(`${REGISTRY}: [local_asr] offer must be true or false`);
  for (const sys of LOCAL_ASR_SYSTEMS) if (!raw.assets?.local_asr?.[sys]) throw new Error(`${REGISTRY}: [assets.local_asr] ${sys} missing`);
  return { product, tags: raw.tags ?? {}, assets: raw.assets ?? {}, channels, localAsrOffer: offer };
}

const VERSION = /^\d+\.\d+\.\d+$/;
let slugOf = "";
/** {version} and {slug} (brand.toml's) in an asset or tag pattern. */
const fill = (pattern: string, version: string) => pattern.replaceAll("{version}", version).replaceAll("{slug}", slugOf);

/** The release name of asset `sys.key` at `version`. */
export function assetName(reg: Registry, ref: string, version: string): string {
  const [sys, key] = ref.split(".");
  const pattern = reg.assets[sys]?.[key];
  if (!pattern) throw new Error(`unknown asset ${ref} (${REGISTRY} [assets.${sys}])`);
  return fill(pattern, version);
}

/** Every {{…}} in `text` replaced; throws naming each placeholder it cannot fill. */
export function renderText(reg: Registry, text: string, input: RenderInput): string {
  const product = { ...reg.product };
  const missing: string[] = [];
  const out = text.replace(/\{\{([A-Za-z0-9_]+)(?::([A-Za-z0-9_.]+))?\}\}/g, (whole, name: string, arg?: string) => {
    const tagOf = (sys: string) => {
      const t = reg.tags[sys];
      if (!t) throw new Error(`unknown system ${sys} in ${whole}`);
      return fill(t, input.version);
    };
    const productValue = (k: string) => {
      const v = product[k];
      if (v) return v;
      if (input.example && EXAMPLE_PRODUCT[k]) return EXAMPLE_PRODUCT[k];
      missing.push(`product.${k}`);
      return whole;
    };
    const sha = (ref: string) => {
      assetName(reg, ref, input.version); // the asset must exist in the registry
      const h = input.sha256[ref] ?? (input.example ? EXAMPLE_SHA : undefined);
      if (!h) {
        missing.push(`sha256 of ${ref}`);
        return whole;
      }
      if (!/^[0-9a-f]{64}$/i.test(h)) throw new Error(`sha256 of ${ref} is not 64 hex digits`);
      return h.toLowerCase();
    };
    // Homebrew's own install-step tokens ({{appdir}} and the like, expanded by brew at install time) pass through.
    if (name === "HOMEBREW" && arg && /^[a-z_]+$/.test(arg)) return `{{${arg}}}`;
    if (name === "VERSION" && !arg) return input.version;
    if (name === "DATE" && !arg) return input.date;
    if (name === "TAG" && arg) return tagOf(arg);
    if ((name === "URL" || name === "URL_RUBY") && arg) {
      const [sys] = arg.split(".");
      const url = `https://github.com/${productValue("owner")}/${productValue("repo")}/releases/download/${tagOf(sys)}/${assetName(reg, arg, input.version)}`;
      // URL_RUBY: the version written as Ruby's #{version}, so a cask's url follows its version stanza
      // (brew audit: "Use `sha256 :no_check` when URL is unversioned" for a URL with the number typed in).
      return name === "URL" ? url : url.split(input.version).join("#{version}");
    }
    if (name === "ASSET" && arg) return assetName(reg, arg, input.version);
    if (name === "SHA256" && arg) return sha(arg);
    if (name === "SHA256_UPPER" && arg) return sha(arg).toUpperCase();
    if (!arg && name in product) return productValue(name);
    throw new Error(`unknown placeholder ${whole}`);
  });
  if (missing.length) throw new Error(`cannot render: ${[...new Set(missing)].join(", ")} (fill ${REGISTRY}, pass --assets or --sha256, or --example for the gate)`);
  return out;
}

/** Checksums of the assets found in `dir` under their release names. */
export function checksumsFrom(reg: Registry, dir: string, version: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [sys, keys] of Object.entries(reg.assets))
    for (const key of Object.keys(keys)) {
      const f = join(dir, assetName(reg, `${sys}.${key}`, version));
      if (existsSync(f)) out[`${sys}.${key}`] = createHash("sha256").update(readFileSync(f)).digest("hex");
    }
  return out;
}

/**
 * Whether a release builds the MSIX (owner, 2026-12-09, item 132). The MSIX carries the package identity Partner Center
 * assigns (product.msstore_identity_name and msstore_publisher). With both filled it is built. With either empty and the
 * Store job off (the repository variable MSSTORE_PUBLISH not 'true') it is skipped, and the zip and every other file still
 * ship. With either empty and the Store job on, the release refuses: the Store cannot take a package without its identity.
 * Never filled with example values: the dry run decides exactly as a release does.
 */
export function msixPlan(product: Record<string, string>, storePublish: boolean): { build: boolean; reason: string } {
  const missing = ["msstore_identity_name", "msstore_publisher"].filter((k) => !(product[k] ?? "").trim());
  if (missing.length === 0) return { build: true, reason: "the Store identity is filled" };
  const what = `${missing.map((k) => `product.${k}`).join(", ")} empty in ${REGISTRY}`;
  if (storePublish) throw new Error(`MSSTORE_PUBLISH is 'true' but ${what}: fill the identity Partner Center assigned, or turn the Store job off`);
  return { build: false, reason: `${what} and the Store job off: no MSIX this release (the zip and every other file still ship)` };
}

/** The systems that have a local speech engine helper, each an [assets.local_asr] key. */
export const LOCAL_ASR_SYSTEMS = ["mac", "windows", "linux"] as const;

/**
 * Whether a release builds, pins and uploads the local speech engine's helper (stage 2; owner's switch [local_asr]
 * offer). "off": no helper is built and every app is built without the `local-asr` feature, so a release is exactly
 * what it was before the engine existed; "build": each system's job builds its helper first and its app with the
 * feature and the helper's pin. `override` is for a rehearsal of the on path only; the workflow never passes it.
 */
export function localAsrPlan(reg: Registry, override?: boolean): { build: boolean; reason: string } {
  const offer = override ?? reg.localAsrOffer;
  const why = override === undefined ? `[local_asr] offer = ${offer} in ${REGISTRY}` : `--offer ${override} (a rehearsal; ${REGISTRY} says ${reg.localAsrOffer})`;
  return offer
    ? { build: true, reason: `${why}: every system's helper is built, pinned into its app and uploaded` }
    : { build: false, reason: `${why}: no helper, no pin, every app built without the local-asr feature` };
}

/**
 * The pin a release writes into its app for one system's helper: `<asset> <bytes> <sha256>`, the line
 * crates/core/src/local_asr/helper.rs parses (on Windows and Linux compiled in as DICTATION_LOCAL_ASR_HELPER_PIN, on
 * the Mac the bundle's Contents/Resources/local-asr-helper.pin). The asset is the helper file itself, renamed.
 */
export function localAsrPin(reg: Registry, system: string, version: string, file: string): { asset: string; line: string } {
  if (!(LOCAL_ASR_SYSTEMS as readonly string[]).includes(system)) throw new Error(`--system must be one of ${LOCAL_ASR_SYSTEMS.join(", ")}`);
  if (!VERSION.test(version)) throw new Error(`--version must be X.Y.Z, got ${version}`);
  const bytes = readFileSync(file);
  if (bytes.length === 0) throw new Error(`${file} is empty`);
  const asset = assetName(reg, `local_asr.${system}`, version);
  return { asset, line: `${asset} ${bytes.length} ${createHash("sha256").update(bytes).digest("hex")}` };
}

/** Renders the chosen channels into `out/<channel>/<template path>`; returns the files written. */
export function render(root: string, reg: Registry, input: RenderInput, out: string, only: string[] = []): string[] {
  if (!VERSION.test(input.version)) throw new Error(`--version must be X.Y.Z, got ${input.version}`);
  if (!/^\d{4}-\d{2}-\d{2}$/.test(input.date)) throw new Error(`--date must be YYYY-MM-DD, got ${input.date}`);
  for (const id of only) if (!reg.channels.some((c) => c.id === id)) throw new Error(`unknown channel ${id}`);
  const written: string[] = [];
  for (const ch of reg.channels.filter((c) => only.length === 0 || only.includes(c.id))) {
    for (const t of ch.templates) {
      const text = renderText(reg, readFileSync(join(root, TEMPLATES, t), "utf8"), input);
      const dest = join(out, ch.id, t);
      mkdirSync(dirname(dest), { recursive: true });
      writeFileSync(dest, text);
      written.push(dest);
    }
  }
  return written;
}

/** Parses one rendered file by its kind; returns a problem or null. */
export function parseProblem(file: string, text: string): string | null {
  // Our placeholders have no spaces; GitHub's own `${{ expr }}` in the workflow template has them.
  // A cask may keep Homebrew's own install-step tokens ({{appdir}} and the like), which brew expands at install time
  // and {{HOMEBREW:<token>}} renders on purpose.
  const ours = file.endsWith(".rb") ? text.replace(/\{\{(?:appdir|staged_path|caskroom_path|temp)\}\}/g, "") : text;
  if (/\{\{[A-Za-z0-9_]+(?::[^}]*)?\}\}/.test(ours)) return `${file}: a placeholder is left`;
  try {
    if (/\.ya?ml$/.test(file)) Bun.YAML.parse(text);
    else if (file.endsWith(".json")) JSON.parse(text);
    else if (file.endsWith(".xml")) {
      const root = /<Package[\s>]/.test(text) ? "Package" : "component"; // the MSIX manifest, or AppStream
      if (!text.startsWith("<?xml ") || !new RegExp(`</${root}>\\s*$`).test(text)) return `${file}: not a complete ${root === "Package" ? "MSIX manifest" : "AppStream document"}`;
    } else if (file.endsWith(".sh")) {
      const r = Bun.spawnSync(["sh", "-n", file], { stderr: "pipe" });
      if (r.exitCode !== 0) return `${file}: sh -n: ${r.stderr.toString().trim()}`;
    } else if (file.endsWith(".rb")) {
      // Ruby is optional on a gate host (a Mac has Homebrew's or proto's); without it the cask is only placeholder-checked.
      if (Bun.which("ruby")) {
        const r = Bun.spawnSync(["ruby", "-c", file], { stdout: "pipe", stderr: "pipe" });
        if (r.exitCode !== 0) return `${file}: ruby -c: ${r.stderr.toString().trim()}`;
      }
    } else if (file.endsWith(".desktop")) {
      if (!text.startsWith("[Desktop Entry]\n")) return `${file}: not a desktop entry`;
    }
  } catch (e) {
    return `${file}: ${e instanceof Error ? e.message : e}`;
  }
  return null;
}

/** The gate: every channel's templates render with --example and parse. Returns the problems. */
export function check(root: string): string[] {
  const reg = loadRegistry(root);
  const dir = mkdtempSync(join(tmpdir(), "release-channels-"));
  try {
    const files = render(root, reg, { version: "1.2.3", date: "2026-01-02", sha256: {}, example: true }, dir);
    return files.map((f) => parseProblem(f, readFileSync(f, "utf8"))).filter((p): p is string => p !== null);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

// ── package, sums, publish: the release's channel steps ───────────────────────────────────────────
export interface RunResult {
  code: number;
  out: string;
  err: string;
}
/** The one way this file starts an outside program (tests pass a fake, --dry-run a printer). */
export type Run = (argv: string[], opts?: { cwd?: string }) => RunResult;
export const realRun: Run = (argv, opts) => {
  const r = Bun.spawnSync(argv, { cwd: opts?.cwd, stdout: "pipe", stderr: "pipe" });
  return { code: r.exitCode ?? 1, out: r.stdout.toString(), err: r.stderr.toString() };
};
export const dryRun = (log: (s: string) => void): Run => (argv, opts) => {
  log(`would run${opts?.cwd ? ` (in ${opts.cwd})` : ""}: ${argv.map((a) => (/[\s"'$]/.test(a) ? JSON.stringify(a) : a)).join(" ")}`);
  return { code: 0, out: "", err: "" };
};

export interface Ctx {
  root: string;
  reg: Registry;
  version: string;
  assets: string; // the folder holding the release's files under their release names
  run: Run;
  dry: boolean;
  log: (s: string) => void;
  /** Seconds between looks for the signing run; 0 in tests. */
  pollSeconds: number;
}
export interface ChannelResult {
  channel: string;
  status: "ok" | "unchanged" | "failed" | "skipped";
  detail: string;
}

const must = (ctx: Ctx, argv: string[], what: string, opts?: { cwd?: string }): string => {
  const r = ctx.run(argv, opts);
  if (r.code !== 0) throw new Error(`${what} failed (exit ${r.code}): ${(r.err || r.out).trim().split("\n").slice(-3).join(" | ")}`);
  return r.out.trim();
};
const tagOf = (ctx: Ctx) => fill(ctx.reg.tags.all, ctx.version);
const repoOf = (ctx: Ctx) => `${ctx.reg.product.owner}/${ctx.reg.product.repo}`;
const file = (ctx: Ctx, ref: string) => assetName(ctx.reg, ref, ctx.version);

/** Renders one channel's templates (checksums from the assets folder) into a fresh folder. */
function renderChannel(ctx: Ctx, id: string): string {
  const out = mkdtempSync(join(tmpdir(), `vanspeak-${id}-`));
  const input = { version: ctx.version, date: new Date().toLocaleDateString("en-CA"), sha256: checksumsFrom(ctx.reg, ctx.assets, ctx.version), example: ctx.dry };
  render(ctx.root, ctx.reg, input, out, [id]);
  return join(out, id);
}

/** Every registered asset present in the folder, as `<sha256>  <name>` lines sorted by name. */
export function sumsText(reg: Registry, dir: string, version: string): string {
  const sums = checksumsFrom(reg, dir, version);
  return Object.entries(sums)
    .filter(([ref]) => !ref.startsWith("all."))
    .map(([ref, h]) => `${h}  ${assetName(reg, ref, version)}`)
    .toSorted((a, b) => (a.slice(66) < b.slice(66) ? -1 : 1))
    .join("\n") + "\n";
}

/** The package step: the .deb, the .rpm and install.sh, written into the assets folder before SHA256SUMS. */
export function packageChannels(ctx: Ctx, nfpm: string[] = ["nfpm"]): ChannelResult[] {
  return ctx.reg.channels.filter((c) => c.step === "package").map((c) => isolate(c, () => {
    const rendered = renderChannel(ctx, c.id);
    if (c.id === "deb-rpm") {
      const tar = join(ctx.assets, file(ctx, "linux.tar"));
      if (!existsSync(tar)) throw new Error(`${basename(tar)} is not in ${ctx.assets}`);
      const stage = mkdtempSync(join(tmpdir(), `${ctx.reg.product.slug}-nfpm-`));
      must(ctx, ["tar", "-xzf", tar, "-C", stage], "unpacking the Linux tar.gz");
      cpSync(join(rendered, "linux/nfpm.yaml"), join(stage, "nfpm.yaml"));
      // The package's install and remove script (it rebuilds udev's hwdb for the device profiles' remap).
      cpSync(join(rendered, "linux/hwdb-update.sh"), join(stage, "hwdb-update.sh"));
      chmodSync(join(stage, "hwdb-update.sh"), 0o755);
      for (const p of ["deb", "rpm"]) must(ctx, [...nfpm, "package", "-f", "nfpm.yaml", "-p", p, "-t", ctx.assets], `nfpm ${p}`, { cwd: stage });
      const want = [file(ctx, "linux.deb"), file(ctx, "linux.rpm")];
      const missing = ctx.dry ? [] : want.filter((w) => !existsSync(join(ctx.assets, w)));
      if (missing.length) throw new Error(`nfpm did not write ${missing.join(", ")} (its file names changed?)`);
      return { status: "ok", detail: want.join(", ") };
    }
    if (c.id === "install-script") {
      cpSync(join(rendered, "scripts/install.sh"), join(ctx.assets, file(ctx, "linux.install")));
      return { status: "ok", detail: file(ctx, "linux.install") };
    }
    throw new Error(`no package step is written for ${c.id}`);
  }));
}

/** Runs one channel; a thrown error becomes that channel's failure, never the others'. */
function isolate(c: Channel, body: () => { status: ChannelResult["status"]; detail: string }): ChannelResult {
  if (!c.authorised) return { channel: c.id, status: "failed", detail: `not authorised: channels.${c.id}.authorised is empty in ${REGISTRY}` };
  try {
    return { channel: c.id, ...body() };
  } catch (e) {
    return { channel: c.id, status: "failed", detail: e instanceof Error ? e.message : String(e) };
  }
}

/** The release's assets this channel needs, by registry reference. */
const NEEDS: Record<string, string[]> = {
  "homebrew-tap": ["mac.zip"],
  "direct-download": ["mac.zip"],
  winget: ["windows.zip"],
  "deb-rpm": ["linux.deb", "linux.rpm"],
  "install-script": ["linux.install"],
  msstore: ["windows.msix"],
  "linux-repo": ["linux.deb", "linux.rpm"],
};

function onRelease(ctx: Ctx, refs: string[]): void {
  if (ctx.dry) return;
  const names = new Set(must(ctx, ["gh", "release", "view", tagOf(ctx), "-R", repoOf(ctx), "--json", "assets", "--jq", ".assets[].name"], "reading the release's assets").split("\n"));
  const missing = refs.map((r) => file(ctx, r)).filter((n) => !names.has(n));
  if (missing.length) throw new Error(`the release ${tagOf(ctx)} lacks ${missing.join(", ")}`);
}

function publishTap(ctx: Ctx, rendered: string): { status: ChannelResult["status"]; detail: string } {
  const slug = ctx.reg.product.slug;
  const work = mkdtempSync(join(tmpdir(), `${slug}-tap-`));
  const dir = join(work, "tap");
  must(ctx, ["git", "clone", "--depth", "1", `https://github.com/${ctx.reg.product.tap_repo}.git`, dir], "cloning the tap");
  mkdirSync(join(dir, "Casks"), { recursive: true });
  // A cask's file is named after its token (the slug).
  cpSync(join(rendered, "homebrew/Casks/cask.rb"), join(dir, `Casks/${slug}.rb`));
  must(ctx, ["git", "add", `Casks/${slug}.rb`], "git add", { cwd: dir });
  if (!ctx.dry && ctx.run(["git", "diff", "--cached", "--quiet"], { cwd: dir }).code === 0) return { status: "unchanged", detail: `the tap already has ${ctx.version}` };
  // Dated +0000 whatever the runner's zone (release.yml also sets TZ=UTC): the tap is public and keeps every commit.
  must(ctx, ["env", "TZ=UTC", "git", "commit", "-q", "-m", `${slug} ${ctx.version}`], "git commit", { cwd: dir });
  must(ctx, ["git", "push", "origin", "HEAD"], "pushing the tap", { cwd: dir });
  return { status: "ok", detail: `${ctx.reg.product.tap_repo}: ${slug} ${ctx.version}` };
}

/** The Microsoft Store: the release's MSIX submitted with the msstore CLI, which the job has configured (tenant, seller
 * and client ids, and a client assertion from the workflow's OIDC token: release.yml publish-msstore). The Store
 * certifies the package and re-signs it; a submission already in progress for this version is left alone. */
function publishMsstore(ctx: Ctx): { status: ChannelResult["status"]; detail: string } {
  const id = ctx.reg.product.msstore_product_id;
  if (!id) throw new Error(`product.msstore_product_id is empty in ${REGISTRY}: reserve the name in Partner Center first (release/infra/README.md)`);
  const msix = join(ctx.assets, file(ctx, "windows.msix"));
  if (!ctx.dry && !existsSync(msix)) throw new Error(`${basename(msix)} is not in ${ctx.assets}`);
  const status = ctx.run(["msstore", "submission", "status", id]);
  if (status.code === 0 && new RegExp(`\\b${ctx.version.replaceAll(".", "\\.")}\\.0\\b`).test(status.out) && /InProgress|PendingCommit|CommitStarted|Certification|Publishing/i.test(status.out))
    return { status: "unchanged", detail: `a submission of ${ctx.version} is already in progress` };
  must(ctx, ["msstore", "publish", msix, "--appId", id], "submitting the MSIX to the Microsoft Store");
  return { status: "ok", detail: `submitted ${basename(msix)} to product ${id}; certification takes up to three business days` };
}

/** The apt and rpm repository: the signed tree release/linux-repo.sh built (REPO_DIR, beside the assets) synced to the
 * R2 bucket through its S3 API (aws CLI; the job sets the bucket, endpoint and a bucket-scoped token). Package files
 * first, the signed indexes last, so no client ever reads an index naming a file not yet there; nothing is deleted. */
function publishRepo(ctx: Ctx): { status: ChannelResult["status"]; detail: string } {
  const dir = process.env.RELEASE_REPO_DIR ?? join(ctx.assets, "..", "repo");
  const bucket = process.env.R2_BUCKET;
  const endpoint = process.env.R2_ENDPOINT;
  if (!bucket || !endpoint) throw new Error("R2_BUCKET and R2_ENDPOINT must be set (release.yml publish-linux-repo)");
  if (!ctx.dry && !existsSync(join(dir, "apt", "dists", "stable", "InRelease"))) throw new Error(`${dir} holds no signed repository (release/linux-repo.sh)`);
  const s3 = (args: string[]) => ["aws", "s3", ...args, "--endpoint-url", endpoint, "--only-show-errors"];
  must(ctx, s3(["sync", join(dir, "apt", "pool"), `s3://${bucket}/apt/pool`]), "uploading the .deb");
  must(ctx, s3(["sync", join(dir, "rpm"), `s3://${bucket}/rpm`, "--exclude", "repodata/repomd.xml*", "--exclude", "*.repo"]), "uploading the .rpm and its repodata");
  for (const f of [`${ctx.reg.product.slug}-archive-keyring.gpg`, `${ctx.reg.product.slug}-archive-keyring.asc`]) must(ctx, s3(["cp", join(dir, f), `s3://${bucket}/${f}`]), `uploading ${f}`);
  // Indexes change every release: no cache at Cloudflare's edge, so a client never pairs a new index with an old file.
  const fresh = ["--cache-control", "no-cache, max-age=0"];
  must(ctx, s3(["sync", join(dir, "apt", "dists"), `s3://${bucket}/apt/dists`, ...fresh]), "uploading the signed apt indexes");
  must(ctx, s3(["sync", join(dir, "rpm"), `s3://${bucket}/rpm`, "--exclude", "*", "--include", "repodata/repomd.xml*", "--include", "*.repo", ...fresh]), "uploading the signed repomd.xml");
  return { status: "ok", detail: `${ctx.reg.product.repo_base_url}: ${ctx.version}` };
}

/** The publish step: every publish channel plus the presence check of the package channels' files. */
export function publish(ctx: Ctx, only: string[] = []): ChannelResult[] {
  for (const id of only) if (!ctx.reg.channels.some((c) => c.id === id)) throw new Error(`unknown channel ${id}`);
  const chosen = ctx.reg.channels.filter((c) => only.length === 0 || only.includes(c.id));
  return chosen.map((c) => isolate(c, () => {
    onRelease(ctx, NEEDS[c.id] ?? []);
    if (c.id === "homebrew-tap") return publishTap(ctx, renderChannel(ctx, c.id));
    if (c.id === "msstore") return publishMsstore(ctx);
    if (c.id === "linux-repo") return publishRepo(ctx);
    if (NEEDS[c.id]) return { status: "ok", detail: `on the release: ${NEEDS[c.id].map((r) => file(ctx, r)).join(", ")}` };
    throw new Error(`no publish step is written for ${c.id}`);
  }));
}

/** One line per channel; failures to stderr in capitals, so a failed channel cannot be missed. */
export function report(results: ChannelResult[], log = console.log, err = console.error): number {
  for (const r of results) (r.status === "failed" ? err : log)(`${r.status === "failed" ? "FAILED" : r.status.padEnd(9)}  ${r.channel.padEnd(18)} ${r.detail}`);
  const failed = results.filter((r) => r.status === "failed");
  if (failed.length) err(`release/channels: ${failed.length} of ${results.length} channel(s) FAILED: ${failed.map((r) => r.channel).join(", ")}; the others ran`);
  return failed.length ? 1 : 0;
}

export const SPEC = {
  name: "release/channels.ts",
  registry: REGISTRY,
  templates: TEMPLATES,
  commands: {
    render: { args: ["--version X.Y.Z", "--out DIR", "[--assets DIR]", "[--sha256 sys.key=HEX]...", "[--date YYYY-MM-DD]", "[--channel ID]...", "[--example]"], effect: "writes rendered manifests under DIR/<channel>/; publishes nothing" },
    check: { args: [], effect: "read-only: every template renders with --example and parses" },
    package: { args: ["--version X.Y.Z", "--assets DIR"], effect: "writes the .deb, .rpm and install.sh into DIR (needs nfpm)" },
    sums: { args: ["--version X.Y.Z", "--assets DIR"], effect: "writes DIR/SHA256SUMS over the registered assets present" },
    "local-asr-plan": { args: ["[--offer true|false]"], effect: "read-only: prints build or off for the local speech engine's helper (the reason on stderr); --offer overrides the registry for a rehearsal" },
    "local-asr-pin": { args: ["--system mac|windows|linux", "--version X.Y.Z", "--file HELPER", "[--out DIR]"], effect: "prints the helper's pin line; --out copies the helper into DIR under its release name" },
    "local-asr-assets": { args: ["--version X.Y.Z"], effect: "read-only: prints the release names of every [assets.local_asr] file (the three helpers and their licences), one a line" },
    "msix-plan": { args: ["[--store-publish true|false]"], effect: "read-only: prints build or skip (the reason on stderr); exit 1 when the Store job is on and the identity is empty" },
    publish: { args: ["--version X.Y.Z", "--assets DIR", "[--channel ID]...", "[--dry-run]", "[--json]"], effect: "pushes the tap, submits the MSIX to the Store, syncs the signed apt and rpm repository to R2, checks the release's assets; each channel isolated; --dry-run prints the commands" },
    list: { args: ["[--json]"], effect: "read-only: channels, steps, authorisations, how a release gets there" },
    spec: { args: [], effect: "prints this JSON" },
  },
  exit: { "0": "ok", "1": "failed", "64": "usage" },
};

function flagValues(args: string[], name: string): string[] {
  const out: string[] = [];
  for (let i = 0; i < args.length; i++) if (args[i] === name) {
    const v = args[i + 1];
    if (v === undefined || v.startsWith("--")) throw new Error(`${name} needs a value`);
    out.push(v);
    i++;
  }
  return out;
}

async function main(argv: string[]): Promise<number> {
  const [cmd, ...rest] = argv;
  const root = WORKSPACE;
  if (cmd === "spec") {
    console.log(JSON.stringify(SPEC, null, 2));
    return 0;
  }
  if (cmd === "list") {
    const reg = loadRegistry(root);
    if (rest.includes("--json")) console.log(JSON.stringify(reg.channels, null, 2));
    else for (const c of reg.channels) console.log(`${c.step.padEnd(8)} ${c.system.padEnd(8)} ${c.id.padEnd(18)} ${c.authorised ? "authorised" : "NOT AUTHORISED"}  ${c.how}`);
    return 0;
  }
  if (cmd === "check") {
    const problems = check(root);
    for (const p of problems) console.error(p);
    if (problems.length === 0) console.log(`release/channels: every template renders and parses (${loadRegistry(root).channels.length} channels)`);
    return problems.length ? 1 : 0;
  }
  if (cmd === "msix-plan") {
    const [publish = "false"] = flagValues(rest, "--store-publish");
    if (publish !== "true" && publish !== "false") {
      console.error("msix-plan: --store-publish must be true or false");
      return 64;
    }
    const plan = msixPlan(loadRegistry(root).product, publish === "true");
    console.error(`release/channels: ${plan.reason}`);
    console.log(plan.build ? "build" : "skip");
    return 0;
  }
  if (cmd === "local-asr-plan") {
    const [offer] = flagValues(rest, "--offer");
    if (offer !== undefined && offer !== "true" && offer !== "false") {
      console.error("local-asr-plan: --offer must be true or false");
      return 64;
    }
    const plan = localAsrPlan(loadRegistry(root), offer === undefined ? undefined : offer === "true");
    console.error(`release/channels: ${plan.reason}`);
    console.log(plan.build ? "build" : "off");
    return 0;
  }
  if (cmd === "local-asr-pin" || cmd === "local-asr-assets") {
    const [version] = flagValues(rest, "--version");
    const reg = loadRegistry(root);
    if (!version || !VERSION.test(version)) {
      console.error(`${cmd} needs --version X.Y.Z`);
      return 64;
    }
    if (cmd === "local-asr-assets") {
      for (const key of Object.keys(reg.assets.local_asr)) console.log(assetName(reg, `local_asr.${key}`, version));
      return 0;
    }
    const [system] = flagValues(rest, "--system");
    const [file] = flagValues(rest, "--file");
    if (!system || !file) {
      console.error("local-asr-pin needs --system mac|windows|linux, --version X.Y.Z and --file HELPER");
      return 64;
    }
    const pin = localAsrPin(reg, system, version, file);
    const [out] = flagValues(rest, "--out");
    if (out) {
      mkdirSync(out, { recursive: true });
      cpSync(file, join(out, pin.asset));
      chmodSync(join(out, pin.asset), 0o755);
    }
    console.log(pin.line);
    return 0;
  }
  if (cmd === "render") {
    const [version] = flagValues(rest, "--version");
    const [out] = flagValues(rest, "--out");
    if (!version || !out) {
      console.error("render needs --version X.Y.Z and --out DIR");
      return 64;
    }
    const reg = loadRegistry(root);
    const [assets] = flagValues(rest, "--assets");
    const sha256 = assets ? checksumsFrom(reg, assets, version) : {};
    for (const kv of flagValues(rest, "--sha256")) {
      const m = /^([a-z]+\.[a-z0-9]+)=([0-9a-fA-F]{64})$/.exec(kv);
      if (!m) throw new Error(`--sha256 must be sys.key=<64 hex>, got ${kv}`);
      sha256[m[1]] = m[2];
    }
    const [date] = flagValues(rest, "--date");
    const files = render(root, reg, { version, date: date ?? new Date().toLocaleDateString("en-CA"), sha256, example: rest.includes("--example") }, out, flagValues(rest, "--channel"));
    for (const f of files) console.log(f);
    return 0;
  }
  if (cmd === "package" || cmd === "sums" || cmd === "publish") {
    const [version] = flagValues(rest, "--version");
    const [assets] = flagValues(rest, "--assets");
    if (!version || !VERSION.test(version) || !assets) {
      console.error(`${cmd} needs --version X.Y.Z and --assets DIR`);
      return 64;
    }
    const reg = loadRegistry(root);
    if (cmd === "sums") {
      writeFileSync(join(assets, assetName(reg, "all.sums", version)), sumsText(reg, assets, version));
      console.log(join(assets, assetName(reg, "all.sums", version)));
      return 0;
    }
    const dry = rest.includes("--dry-run");
    const ctx: Ctx = { root, reg, version, assets, dry, run: dry ? dryRun(console.log) : realRun, log: console.log, pollSeconds: 3 };
    const results = cmd === "package" ? packageChannels(ctx) : publish(ctx, flagValues(rest, "--channel"));
    if (rest.includes("--json")) console.log(JSON.stringify(results, null, 2));
    return report(results);
  }
  console.error("usage: bun release/channels.ts render|package|sums|publish --version X.Y.Z ... | check | list [--json] | spec");
  return 64;
}

if (import.meta.main) {
  try {
    process.exit(await main(process.argv.slice(2)));
  } catch (e) {
    console.error(`release/channels: ${e instanceof Error ? e.message : e}`);
    process.exit(1);
  }
}
