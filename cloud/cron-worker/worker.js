// Cloudflare Worker for the shop social autopilot (free plan, no laptop needed).
// ES module, no dependencies. Secrets come from env, never hard-coded.
//
// Jobs:
//   * cron triggers start the GitHub workflows (zimage at 12:20 UTC, autopilot loops)
//   * every 6 h it starts digest.yml, which sends the one Telegram status message
//   * POST /alert          -> Telegram (header X-Cron-Secret), same title once per 30 min
//   * POST /webhooks/github -> Telegram when a workflow run fails (HMAC checked)
//   * GET  /run?cron=..  runs one cron by hand (header X-Cron-Secret; key in the URL is no longer accepted)
//   * GET  /health
// (30 Nov 2026: this replaced the planned Hugging Face Space, because HF now
//  needs a paid plan for Docker Spaces.)
//
// Secrets: GH_TOKEN, GH_REPO, GH_REF (default master), CRON_SECRET,
//          TELEGRAM_BOT_TOKEN, TELEGRAM_CHAT_ID, SMA_WEBHOOK_SECRET
// (3 Dec 2026: the old storage summary and GET /summary were removed; digest.yml replaced them.)

// One table: cron string (must match the Worker's cron triggers exactly) -> action.
// Free plan allows 5 cron triggers PER ACCOUNT and the account's other worker
// ("nilo") uses 1, so this table must stay at 4. Loops (src/slots.rs, retimed 3 Dec 2026 for
// US viewers): loop a 16:00 UTC, loop b 23:00 UTC (Parent Shop +30 min).
//   12:20 UTC starts zimage (Kaggle pictures for loop a);
//   14:20/15:20 make loop a, 21:20/22:20 make loop b (only slots still empty);
//   posts: 16:10-19:10 for loop a, 23:10-02:10 for loop b.
export const ACTIONS = {
  "20 12,14,15,21,22 * * *": {
    type: "dispatch",
    byHour: { 12: { workflow: "zimage.yml", inputs: {} } },
    workflow: "autopilot.yml",
    inputs: { make: "1" },
  },
  "10,40 0,16,17,23 * * *": { type: "dispatch", workflow: "autopilot.yml", inputs: { make: "0" } },
  "10 1,2,18,19 * * *": { type: "dispatch", workflow: "autopilot.yml", inputs: { make: "0" } },
  // 00:00 / 06:00 / 12:00 / 18:00 UTC: one status message, built by `sma --cli digest` on GitHub.
  "0 */6 * * *": { type: "dispatch", workflow: "digest.yml", inputs: {}, digest: true },
};

const UA = "sma-cron-worker";
const DEDUPE_SECONDS = 1800;

function s(v) {
  return String(v == null ? "" : v).trim();
}

function json(obj, status = 200) {
  return new Response(JSON.stringify(obj), { status, headers: { "Content-Type": "application/json" } });
}

function sameText(a, b) {
  // Constant-time-ish compare for short secrets.
  a = s(a);
  b = s(b);
  if (!a || !b || a.length !== b.length) return false;
  let d = 0;
  for (let i = 0; i < a.length; i++) d |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return d === 0;
}

// ---------- Telegram ----------
export async function telegram(env, text) {
  const token = s(env.TELEGRAM_BOT_TOKEN);
  const chat = s(env.TELEGRAM_CHAT_ID);
  if (!token || !chat) return { ok: false, status: 0, error: "telegram secrets missing" };
  const res = await fetch(`https://api.telegram.org/bot${token}/sendMessage`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ chat_id: chat, text: String(text).slice(0, 4000), disable_web_page_preview: true }),
    signal: AbortSignal.timeout(20000),
  });
  return { ok: res.ok, status: res.status };
}

export function formatAlert(title, text, level, url) {
  const icon = { info: "ℹ️", warn: "⚠️", error: "🚨" }[level] || "🚨";
  let out = `${icon} ${s(title) || "Alert"}`;
  if (s(text)) out += `\n\n${String(text).slice(0, 3500)}`;
  if (s(url)) out += `\n\n${s(url)}`;
  return out;
}

// The same alert (title + text) only once per 30 min (best effort, per Cloudflare location).
async function seenRecently(title, text = "") {
  try {
    const bytes = new TextEncoder().encode(`${s(title)}
${s(text)}`);
    const hash = [...new Uint8Array(await crypto.subtle.digest("SHA-256", bytes))].map((b) => b.toString(16).padStart(2, "0")).join("");
    const key = new Request(`https://dedupe.sma.invalid/${hash}`);
    const cache = caches.default;
    if (await cache.match(key)) return true;
    await cache.put(key, new Response("1", { headers: { "Cache-Control": `max-age=${DEDUPE_SECONDS}` } }));
  } catch (_) {
    // cache not available (e.g. workers.dev edge cases) -> just send
  }
  return false;
}

export async function sendAlert(env, title, text, level = "error", url = "") {
  if (await seenRecently(title, text)) return { ok: true, skipped: "duplicate within 30 min" };
  const r = await telegram(env, formatAlert(title, text, level, url));
  return { ok: r.ok, status: r.status, error: r.error };
}

// ---------- GitHub ----------
async function dispatchWorkflow(env, file, inputs) {
  const url = `https://api.github.com/repos/${s(env.GH_REPO)}/actions/workflows/${file}/dispatches`;
  const res = await fetch(url, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${s(env.GH_TOKEN)}`,
      Accept: "application/vnd.github+json",
      "User-Agent": UA,
      "X-GitHub-Api-Version": "2022-11-28",
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ ref: s(env.GH_REF) || "master", inputs }),
  });
  // GitHub answers 204 No Content on success.
  return { what: `dispatch ${file}`, ok: res.status === 204, status: res.status };
}

async function hmacHex(secret, body) {
  const key = await crypto.subtle.importKey("raw", new TextEncoder().encode(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  const sig = await crypto.subtle.sign("HMAC", key, body);
  return [...new Uint8Array(sig)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

export function githubFailure(event, payload) {
  if (event !== "workflow_run" || !payload || typeof payload !== "object") return null;
  const run = payload.workflow_run;
  if (!run || run.conclusion !== "failure") return null;
  const repo = payload.repository && payload.repository.full_name ? payload.repository.full_name : "";
  const lines = [];
  if (repo) lines.push(`Repository: ${repo}`);
  if (run.head_branch) lines.push(`Branch: ${run.head_branch}`);
  if (run.event) lines.push(`Started by: ${run.event}`);
  return { title: `GitHub ${run.name || "workflow"} failed`, text: lines.join("\n"), url: run.html_url || "" };
}

// ---------- cron runner ----------
// Runs the action for one cron string. Never throws. Returns a JSON-able result.
export async function runCron(cron, env, when = new Date()) {
  const action = ACTIONS[cron];
  if (!action) return { cron, ok: false, error: "unknown cron" };
  let steps = [];
  try {
    if (action.type === "dispatch") {
      const pick = (action.byHour && action.byHour[when.getUTCHours()]) || action;
      steps = [await dispatchWorkflow(env, pick.workflow, pick.inputs)];
    }
  } catch (err) {
    const msg = s(err && err.message ? err.message : err);
    steps = [{ what: "dispatch", ok: false, status: msg }];
  }
  // Owner gets ONE message per 6 h (the digest). Failed starts are not sent one by one; only
  // when the digest itself cannot start does the worker send a short note instead.
  const bad = steps.filter((x) => !x.ok);
  if (bad.length && action.digest) {
    await telegram(env, `🔴 SMA status could not be built
GitHub did not start the report (${s(bad[0].status)}). Posting may still be running; check GitHub Actions.`);
  } else if (bad.length) {
    console.log(`cron ${cron} failed: ${JSON.stringify(bad)}`);
  }
  return { cron, ok: steps.every((x) => x.ok), steps };
}

export default {
  async scheduled(event, env, ctx) {
    ctx.waitUntil(
      runCron(event.cron, env, new Date(event.scheduledTime || Date.now())).catch(() => {})
    );
  },

  async fetch(req, env) {
    const url = new URL(req.url);
    const path = url.pathname.replace(/\/+$/, "") || "/";

    if (req.method === "GET" && (path === "/health" || path === "/")) return new Response("ok");

    if (req.method === "GET" && path === "/run") {
      if (!sameText(req.headers.get("X-Cron-Secret"), env.CRON_SECRET)) return new Response("forbidden", { status: 403 });
      const result = await runCron(url.searchParams.get("cron") || "", env, new Date());
      return json(result, result.error === "unknown cron" ? 400 : 200);
    }

    if (req.method === "POST" && path === "/alert") {
      if (!sameText(req.headers.get("X-Cron-Secret"), env.CRON_SECRET)) return new Response("forbidden", { status: 403 });
      const raw = await req.text();
      if (raw.length > 16384) return json({ error: "too big" }, 413);
      let b;
      try {
        b = JSON.parse(raw || "{}");
      } catch (_) {
        return json({ error: "bad json" }, 400);
      }
      if (!s(b.title)) return json({ error: "title required" }, 400);
      const r = await sendAlert(env, b.title, b.text, s(b.level) || "error", b.url);
      return json(r, r.ok ? 200 : 502);
    }

    if (req.method === "POST" && path.startsWith("/webhooks/")) {
      const body = await req.arrayBuffer();
      const secret = s(env.SMA_WEBHOOK_SECRET);
      const got = s(req.headers.get("X-Hub-Signature-256"));
      if (!secret || !sameText(got, `sha256=${await hmacHex(secret, body)}`)) return new Response("bad signature", { status: 401 });
      const event = s(req.headers.get("X-GitHub-Event"));
      let payload;
      try {
        payload = JSON.parse(new TextDecoder().decode(body));
      } catch (_) {
        return json({ error: "bad json" }, 400);
      }
      const f = githubFailure(event, payload);
      if (!f) return json({ ignored: event || "event" });
      // Not sent now: the 6-hourly digest lists failed GitHub runs.
      return json({ ok: true, shown: "in the next 6-hour digest" });
    }

    return new Response("not found", { status: 404 });
  },
};
