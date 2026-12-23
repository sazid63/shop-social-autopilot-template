// Dailymotion relay: the laptop's network cannot reach partner.api.dailymotion.com.
// /p/<path>       -> https://partner.api.dailymotion.com/<path>
// /u?to=<url>     -> that Dailymotion upload URL (host must end in dailymotion.com)
// Every call needs header X-Relay-Key = env.RELAY_KEY, so this is not an open proxy.
// Constant-time compare so the key cannot be guessed by timing.
function sameText(a, b) {
  a = String(a || "");
  b = String(b || "");
  if (!a || !b || a.length !== b.length) return false;
  let d = 0;
  for (let i = 0; i < a.length; i++) d |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return d === 0;
}

export default {
  async fetch(req, env) {
    if (!env.RELAY_KEY || !sameText(req.headers.get("x-relay-key"), env.RELAY_KEY)) return new Response("no", { status: 403 });
    const u = new URL(req.url);
    let target;
    if (u.pathname.startsWith("/p/")) {
      target = "https://partner.api.dailymotion.com/" + u.pathname.slice(3) + u.search;
    } else if (u.pathname === "/u") {
      target = u.searchParams.get("to") || "";
      let parsed;
      try { parsed = new URL(target); } catch { return new Response("bad target", { status: 400 }); }
      const h = parsed.hostname;
      if (parsed.protocol !== "https:" || parsed.username || parsed.password || (parsed.port && parsed.port !== "443") ||
          !(h === "dailymotion.com" || h.endsWith(".dailymotion.com"))) {
        return new Response("bad target", { status: 400 });
      }
    } else {
      return new Response("not found", { status: 404 });
    }
    const headers = new Headers(req.headers);
    headers.delete("x-relay-key");
    headers.delete("host");
    const response = await fetch(target, { method: req.method, headers, redirect: "manual",
      body: ["GET", "HEAD"].includes(req.method) ? undefined : req.body });
    if (response.status >= 300 && response.status < 400) {
      return new Response("upstream redirect refused", { status: 502 });
    }
    return response;
  },
};
