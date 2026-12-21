// gpt-dictate-fake-server.ts -- a local stand-in for auth.openai.com/oauth/token and
// chatgpt.com/backend-api/transcribe, so tool/test-gpt-dictate.sh can drive the
// shipped binary's sign-in refresh and transcription without the network.
//
// Behaviour (one scenario per run, chosen by argv[2]):
//   refresh-ok      /oauth/token accepts refresh_token "rt-1" (JSON body, grant_type,
//                   Codex's client id) and returns a new access token (exp +10 d),
//                   refresh token "rt-2" and an id token.
//   refresh-denied  /oauth/token answers 400 {"error":"invalid_grant"}.
//   polish-error    /backend-api/codex/responses answers 500.
//   polish-free     like a free ChatGPT account (measured 2026-11-24): any model but
//                   gpt-6-luna answers 400 model_not_found; luna polishes normally.
//   polish-reply    the polish answer opens like a chat reply ("Sure, here is…").
//   polish-heres    the polish answer is always "Here's the plan for Friday." (a
//                   dictation that opened with fillers before "here's").
//   polish-trickle  the polish answer streams one short delta every 0.5 s for 15 s
//                   (each chunk restarts URLSession's idle timeout).
//   slow-refresh    as refresh-ok, but the answer takes 0.8 s (two processes
//                   refreshing at once). In every scenario "rt-1" works once, as
//                   OpenAI's rotating refresh tokens do: a second use is a 401.
//   transcribe accepts only the bearer printed as NEW_ACCESS (or, in scenario
//   "fresh", the fixture's own token); "revoked" makes the fixture's token 401 once.
//   empty-text      transcribe answers {"text":""}.
//   mandarin        transcribe answers Mandarin with English terms (fixture token).
//   server-error    transcribe answers HTTP 500 "Error in ASR API".
//   slow-transcribe transcribe logs the request, then answers after 5 s. A client that closes the connection
//                   before then is logged as {"client_aborted": <path>, "after_ms"}, with no "path" key, so the
//                   suites' request counts are unchanged (item 473: a cancel
//                   while transcribing must close the socket, not just ignore the answer).
//   slow-polish     transcribe accepts any bearer at once; the polish answers after 5 s, its client abort logged
//                   the same way.
//   flaky-once      the first transcribe answers HTTP 500, later ones "fresh token ok".
//   A WAV upload is logged with its format (channels, rate, bits) from its header.
//   signin          OpenAI's sign-in server, for dictation-core's two sign-ins (any scenario):
//                   GET /oauth/authorize remembers the PKCE challenge and redirects to the
//                   redirect_uri with code "code-b" and the request's state (a browser that
//                   approves at once); /api/accounts/deviceauth/usercode issues code
//                   "ABCD-1234" (interval 1 s) and /api/accounts/deviceauth/token answers
//                   403 (pending) once, then approves; /oauth/token takes the form
//                   grant_type=authorization_code for either, checks the verifier against the
//                   challenge (S256), and returns tokens for signin@example.com, plan plus,
//                   account "acct-signin", refresh token "rt-1".
//   models-newer    GET /backend-api/codex/models (the account's Codex model list, dictation-core's
//                   polish_models) lists today's models plus a newer gpt-6.2-terra, a hidden
//                   gpt-6.3-luna and a Pro-only gpt-6.2-luna; the polish accepts the fixture's
//                   own token. In every other scenario the list answers 404 (no list: the
//                   configured models), so the older cases are unchanged.
//   models-retired  the list marks gpt-6.1-terra as retiring (upgrade -> gpt-7-terra).
//   models-newer-refused  as models-newer, but the polish refuses gpt-6.2-terra (400
//                   model_not_found), so the configured gpt-6.1-terra must answer.
//   proxy           in every scenario, POST /proxy/transcribe stands for a transcription proxy (proxy mode, the
//                   chatgpt module's proxy.rs): the same multipart upload, accepted only with
//                   `Authorization: Bearer proxy-key-0123456789abcdef`, answers " hello from the proxy "; any other
//                   bearer is a 401. Logged as {path, bearerIsProxyKey, headers (their names), name, size}.
// GET /health answers "snippets-editor", as the Snippets editor's server does.
// Prints `PORT <n>` then `NEW_ACCESS <jwt>` on stdout; every request is appended to
// the log file named by argv[3] as one JSON line (no audio bytes).
import { appendFileSync } from "node:fs";
import { createHash } from "node:crypto";

// A stand-in never outlives the test that started it (item 593, 2026-12-13): a suite killed past its trap (SIGKILL, or
// moon stopping a failed gate) left its server running in run-capped's job group. It exits once its parent has ended
// (re-parented, or the pid gone: Windows does not re-parent).
const PARENT = process.ppid;
setInterval(() => {
  let gone = process.ppid !== PARENT;
  try { process.kill(PARENT, 0); } catch { gone = true; }
  if (gone) process.exit(0);
}, 500).unref();

const scenario = process.argv[2] ?? "refresh-ok";
const logPath = process.argv[3] ?? "/dev/null";
const CODEX_CLIENT_ID = "app_EMoamEEZ73f0CkXaXp7hrann";

// Waits `ms`, or until the client closes the connection (Bun aborts the request's signal then): that is logged as
// a client abort ({"client_aborted": path}, no "path" key, so no suite counts it as a request), and true is returned.
async function slow(req: Request, path: string, ms: number): Promise<boolean> {
  const t0 = Date.now();
  const aborted = await new Promise<boolean>((done) => {
    if (req.signal.aborted) return done(true);
    const timer = setTimeout(() => done(false), ms);
    req.signal.addEventListener("abort", () => { clearTimeout(timer); done(true); }, { once: true });
  });
  if (aborted) appendFileSync(logPath, JSON.stringify({ client_aborted: path, after_ms: Date.now() - t0 }) + "\n");
  return aborted;
}

const b64url = (s: string) => Buffer.from(s).toString("base64url");
const jwt = (claims: object) => `${b64url('{"alg":"none"}')}.${b64url(JSON.stringify(claims))}.sig`;
const NEW_ACCESS = jwt({ exp: Math.floor(Date.now() / 1000) + 10 * 86400, tag: "new" });
// Like OpenAI's: a refresh token rotates, so "rt-1" works once; a second use is refused.
let rt1Spent = false;
let transcribeCalls = 0;
// The sign-ins: the browser's PKCE challenge, the device code's verifier and its polls.
let browserChallenge = "";
const DEVICE_VERIFIER = "device-verifier-0123456789";
let devicePolls = 0;
const signedInTokens = () => ({
  id_token: jwt({ email: "signin@example.com", "https://api.openai.com/auth": { chatgpt_plan_type: "plus", chatgpt_account_id: "acct-signin" } }),
  access_token: jwt({ exp: Math.floor(Date.now() / 1000) + 10 * 86400, "https://api.openai.com/auth": { chatgpt_plan_type: "plus" }, "https://api.openai.com/profile": { email: "signin@example.com" } }),
  refresh_token: "rt-1",
});

const server = Bun.serve({
  port: 0,
  hostname: "127.0.0.1",
  async fetch(req) {
    const url = new URL(req.url);
    const auth = req.headers.get("authorization") ?? "";
    if (url.pathname === "/health") return new Response("snippets-editor\n");
    if (url.pathname === "/oauth/authorize") {
      browserChallenge = url.searchParams.get("code_challenge") ?? "";
      appendFileSync(logPath, JSON.stringify({ path: url.pathname, client_id: url.searchParams.get("client_id"), method: url.searchParams.get("code_challenge_method"), redirect: url.searchParams.get("redirect_uri") }) + "\n");
      const back = new URL(url.searchParams.get("redirect_uri") ?? "http://127.0.0.1:1/");
      back.searchParams.set("code", "code-b");
      back.searchParams.set("state", url.searchParams.get("state") ?? "");
      return Response.redirect(back.toString(), 302);
    }
    if (url.pathname === "/api/accounts/deviceauth/usercode") {
      appendFileSync(logPath, JSON.stringify({ path: url.pathname, body: await req.json().catch(() => ({})) }) + "\n");
      return Response.json({ device_auth_id: "dev-1", user_code: "ABCD-1234", interval: "1" });
    }
    if (url.pathname === "/api/accounts/deviceauth/token") {
      appendFileSync(logPath, JSON.stringify({ path: url.pathname, body: await req.json().catch(() => ({})) }) + "\n");
      if (devicePolls++ === 0) return Response.json({ error: "authorization_pending" }, { status: 403 });
      return Response.json({ authorization_code: "code-d", code_verifier: DEVICE_VERIFIER, code_challenge: "" });
    }
    if (url.pathname === "/oauth/token" && (req.headers.get("content-type") ?? "").startsWith("application/x-www-form-urlencoded")) {
      const form = new URLSearchParams(await req.text());
      const verifier = form.get("code_verifier") ?? "";
      appendFileSync(logPath, JSON.stringify({ path: url.pathname, grant_type: form.get("grant_type"), code: form.get("code"), redirect: form.get("redirect_uri") }) + "\n");
      const s256 = createHash("sha256").update(verifier).digest("base64url");
      const ok = form.get("grant_type") === "authorization_code" && form.get("client_id") === CODEX_CLIENT_ID
        && ((form.get("code") === "code-b" && s256 === browserChallenge) || (form.get("code") === "code-d" && verifier === DEVICE_VERIFIER));
      return ok ? Response.json(signedInTokens()) : Response.json({ error: "invalid_grant" }, { status: 400 });
    }
    if (url.pathname === "/oauth/token") {
      const body = await req.json().catch(() => ({}));
      appendFileSync(logPath, JSON.stringify({ path: url.pathname, body }) + "\n");
      if (scenario === "refresh-denied") return Response.json({ error: "invalid_grant" }, { status: 400 });
      if (body.grant_type !== "refresh_token" || body.client_id !== CODEX_CLIENT_ID || body.refresh_token !== "rt-1") {
        return Response.json({ error: "bad_request" }, { status: 400 });
      }
      if (rt1Spent) return Response.json({ error: { code: "refresh_token_reused" } }, { status: 401 });
      rt1Spent = true;
      if (scenario === "slow-refresh") await Bun.sleep(800);
      return Response.json({ access_token: NEW_ACCESS, refresh_token: "rt-2", id_token: jwt({ email: "x@example.com" }) });
    }
    if (url.pathname === "/proxy/transcribe") {
      const form = await req.formData().catch(() => null);
      const file = form?.get("file");
      const ok = auth === "Bearer proxy-key-0123456789abcdef";
      const headers = [...req.headers.keys()].sort();
      appendFileSync(logPath, JSON.stringify({ path: url.pathname, bearerIsProxyKey: ok, headers, name: file instanceof File ? file.name : null, size: file instanceof File ? file.size : 0 }) + "\n");
      if (!ok) return Response.json({ detail: "Unauthorized - invalid key" }, { status: 401 });
      if (!(file instanceof File) || file.size === 0) return Response.json({ error: "no file" }, { status: 400 });
      return Response.json({ text: " hello from the proxy " });
    }
    if (url.pathname === "/backend-api/transcribe") {
      const form = await req.formData().catch(() => null);
      const file = form?.get("file");
      const name = file instanceof File ? file.name : null;
      const size = file instanceof File ? file.size : 0;
      let wav: { channels: number; rate: number; bits: number } | null = null;
      if (file instanceof File && size >= 44) {
        const h = Buffer.from(await file.slice(0, 44).arrayBuffer());
        if (h.toString("latin1", 0, 4) === "RIFF" && h.toString("latin1", 8, 12) === "WAVE") {
          wav = { channels: h.readUInt16LE(22), rate: h.readUInt32LE(24), bits: h.readUInt16LE(34) };
        }
      }
      // How the body came: its declared length and transfer coding, and the uploaded file's SHA-256
      // (the streamed body must carry the recording's exact bytes, not chunked; 2026-11-29).
      const sha256 = file instanceof File ? new Bun.CryptoHasher("sha256").update(await file.arrayBuffer()).digest("hex") : null;
      const contentLength = req.headers.get("content-length");
      const transferEncoding = req.headers.get("transfer-encoding");
      appendFileSync(logPath, JSON.stringify({ path: url.pathname, bearerIsNew: auth === `Bearer ${NEW_ACCESS}`, name, size, wav, sha256, contentLength, transferEncoding }) + "\n");
      if (!(file instanceof File) || size === 0) return Response.json({ error: "no file" }, { status: 400 });
      transcribeCalls++;
      if (scenario === "flaky-once") {
        return transcribeCalls === 1 ? Response.json({ detail: "Error in ASR API" }, { status: 500 }) : Response.json({ text: "fresh token ok" });
      }
      if (scenario === "empty-text") return Response.json({ text: "" });
      if (scenario === "server-error") return Response.json({ detail: "Error in ASR API" }, { status: 500 });
      if (scenario === "mandarin") return Response.json({ text: "我们先 push 到 GitHub，然后开 pull request。" });
      if (scenario === "slow-transcribe") {
        if (await slow(req, url.pathname, 5000)) return new Response(null, { status: 499 });
        return Response.json({ text: "too late" });
      }
      if (scenario === "slow-polish" && auth.startsWith("Bearer ")) return Response.json({ text: "words to polish" });
      if (auth === `Bearer ${NEW_ACCESS}`) return Response.json({ text: " hello from the fake ", asset_ttl: "30d" });
      if (scenario === "fresh" && auth.startsWith("Bearer ")) return Response.json({ text: "fresh token ok" });
      return Response.json({ detail: "Unauthorized - Invalid access token" }, { status: 401 });
    }
    if (url.pathname === "/backend-api/codex/models") {
      appendFileSync(logPath, JSON.stringify({ path: url.pathname, client_version: url.searchParams.get("client_version"), account: req.headers.get("chatgpt-account-id"), bearer: auth.startsWith("Bearer ") }) + "\n");
      if (!scenario.startsWith("models-")) return new Response("not found", { status: 404 });
      const m = (slug: string, extra: object = {}) => ({ slug, visibility: "list", available_in_plans: ["free", "plus", "pro"],
        supported_reasoning_levels: [{ effort: "low" }, { effort: "medium" }], service_tiers: [{ id: "priority", name: "Fast" }], upgrade: null, ...extra });
      const models = scenario === "models-retired"
        ? [m("gpt-6.2-sol"), m("gpt-6.1-terra", { upgrade: { model: "gpt-7-terra", retirement_at: "2026-12-23T20:00:00Z" } }), m("gpt-7-terra"), m("gpt-6-luna")]
        : [m("gpt-6.2-sol"), m("gpt-6.2-terra"), m("gpt-6.1-terra"), m("gpt-reserve", { visibility: "hide" }), m("gpt-6-luna"),
           m("gpt-6.3-luna", { visibility: "hide" }), m("gpt-6.2-luna", { available_in_plans: ["pro"] })];
      return Response.json({ models });
    }
    if (url.pathname === "/backend-api/codex/responses") {
      // The polish step (PolishEngine.swift). Logs the request's shape (never a
      // token) and streams back the transcript with a trailing "[polished]" as
      // server-sent events, the way the real endpoint does.
      const body = await req.json().catch(() => ({}));
      const text: string = body?.input?.[0]?.content?.[0]?.text ?? "";
      const transcript = (text.match(/<transcript>\n([\s\S]*)\n<\/transcript>/) ?? [, ""])[1];
      if ((scenario === "polish-free" && body.model !== "gpt-6-luna") || (scenario === "models-newer-refused" && body.model === "gpt-6.2-terra")) {
        appendFileSync(logPath, JSON.stringify({ path: url.pathname, model: body.model, refused: true }) + "\n");
        return Response.json({ detail: `The '${body.model}' model is not supported when using Codex with a ChatGPT account.`,
          error: { type: "invalid_request_error", code: "model_not_found" } }, { status: 400 });
      }
      appendFileSync(logPath, JSON.stringify({
        path: url.pathname, model: body.model, effort: body.reasoning?.effort ?? null, service_tier: body.service_tier ?? null,
        store: body.store, stream: body.stream, tool_choice: body.tool_choice, account: req.headers.get("chatgpt-account-id"),
        instructions_head: String(body.instructions ?? "").slice(0, 60), instructions_has_task: String(body.instructions ?? "").includes("Task:"),
        has_keyterms: text.startsWith("Keyterms ("), transcript,
      }) + "\n");
      if (scenario === "polish-error") return Response.json({ detail: "boom" }, { status: 500 });
      if (scenario === "slow-polish" && await slow(req, url.pathname, 5000)) return new Response(null, { status: 499 });
      if (scenario !== "fresh" && scenario !== "slow-polish" && !scenario.startsWith("models-") && auth !== `Bearer ${NEW_ACCESS}`) return Response.json({ detail: "Unauthorized" }, { status: 401 });
      const sse = (e: object & { type: string }) => `event: ${e.type}\ndata: ${JSON.stringify(e)}\n\n`;
      if (scenario === "polish-trickle") {
        let k = 0;
        const enc = new TextEncoder();
        const stream = new ReadableStream({
          async pull(ctrl) {
            if (k >= 30) {
              ctrl.enqueue(enc.encode(sse({ type: "response.output_text.done", text: "late ".repeat(30) }) + sse({ type: "response.completed", response: {} })));
              ctrl.close();
              return;
            }
            await Bun.sleep(500);
            ctrl.enqueue(enc.encode(sse({ type: "response.output_text.delta", delta: "late " })));
            k++;
          },
        });
        return new Response(stream, { headers: { "content-type": "text/event-stream" } });
      }
      const out = scenario === "polish-reply" ? "Sure, here is the cleaned text: " + transcript
        : scenario === "polish-heres" ? "Here's the plan for Friday." : transcript + " [polished]";
      const half = Math.floor(out.length / 2);
      const events = [
        { type: "response.output_text.delta", delta: out.slice(0, half) },
        { type: "response.output_text.delta", delta: out.slice(half) },
        { type: "response.output_text.done", text: out },
        { type: "response.completed", response: { output: [{ content: [{ type: "output_text", text: out }] }] } },
      ];
      return new Response(events.map(sse).join(""),
        { headers: { "content-type": "text/event-stream" } });
    }
    return new Response("not found", { status: 404 });
  },
});

console.log(`PORT ${server.port}`);
console.log(`NEW_ACCESS ${NEW_ACCESS}`);
