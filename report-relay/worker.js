// mesh vst report relay (Cloudflare Worker).
//
// The plugin POSTs a crash or bug report as JSON to /report. The relay turns
// it into a GitHub issue in REPO (labels `report` and the kind), or into a
// comment on the open issue with the same signature, so a crash that many
// people hit stays one issue. The GitHub token (issues: write on REPO only)
// lives here as the secret GITHUB_TOKEN, never in the plugin.
//
// Limits: 512 KB per report, RATE_LIMITER (when bound) per client IP.

const MAX_BYTES = 512 * 1024;
const KINDS = ["panic", "native", "wgpu", "bug"];
// GitHub's issue body limit is 65536 characters.
const BODY_MAX = 60000;

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (request.method === "GET" && url.pathname === "/") {
      return text("mesh vst report relay: POST /report");
    }
    if (request.method !== "POST" || url.pathname !== "/report") {
      return text("not found", 404);
    }
    if (env.RATE_LIMITER) {
      const ip = request.headers.get("CF-Connecting-IP") || "unknown";
      const { success } = await env.RATE_LIMITER.limit({ key: ip });
      if (!success) return text("too many reports, try again later", 429);
    }
    const raw = await request.text();
    if (raw.length > MAX_BYTES) return text("report too large", 413);
    let report;
    try {
      report = JSON.parse(raw);
    } catch {
      return text("not JSON", 400);
    }
    const problem = check(report);
    if (problem) return text(problem, 400);
    try {
      const result = await file(report, env);
      return Response.json(result);
    } catch (e) {
      return text(`GitHub: ${e.message}`, 502);
    }
  },
};

function text(body, status = 200) {
  return new Response(body + "\n", { status, headers: { "content-type": "text/plain; charset=utf-8" } });
}

export function check(r) {
  if (!r || typeof r !== "object") return "report must be an object";
  if (!KINDS.includes(r.kind)) return `kind must be one of ${KINDS.join(", ")}`;
  if (typeof r.message !== "string") return "message missing";
  if (!r.meta || typeof r.meta !== "object") return "meta missing";
  return null;
}

// Same crash, same signature: the kind, the message without numbers and
// addresses, and the first frames.
export async function signature(r) {
  const msg = String(r.message).replace(/0x[0-9a-f]+/gi, "#").replace(/\d+/g, "#");
  const frames = (r.frames || []).slice(0, 4).join(",");
  const data = new TextEncoder().encode(`${r.kind}|${msg}|${r.kind === "bug" ? Math.random() : frames}`);
  const hash = await crypto.subtle.digest("SHA-256", data);
  return [...new Uint8Array(hash)].slice(0, 6).map((b) => b.toString(16).padStart(2, "0")).join("");
}

function clip(s, n) {
  s = String(s ?? "");
  return s.length > n ? s.slice(0, n) + "\n… (cut)" : s;
}

function fence(s) {
  return "```\n" + String(s).replaceAll("```", "``​`") + "\n```";
}

export function metaTable(m) {
  const rows = [
    ["plugin", `${m.plugin_version ?? "?"} (${m.format ?? "?"})`],
    ["OS", `${m.os ?? "?"} ${m.arch ?? ""}`],
    ["host", m.host_exe],
    ["audio", m.sample_rate ? `${m.sample_rate} Hz, max block ${m.max_block ?? "?"}, ${m.layout ?? ""}` : null],
    ["GPU", [m.gpu, m.gpu_backend].filter(Boolean).join(", ") || null],
    ["scale", m.scale],
  ];
  return "| | |\n|---|---|\n" + rows.filter(([, v]) => v !== null && v !== undefined && v !== "").map(([k, v]) => `| ${k} | ${String(v).replaceAll("|", "\\|")} |`).join("\n");
}

export function body(r, sig) {
  const parts = [
    r.note ? `${clip(r.note, 4000)}\n` : null,
    `**${r.kind}**: ${clip(r.message, 2000)}`,
    r.location ? `at \`${clip(r.location, 300)}\`` : null,
    "",
    metaTable(r.meta || {}),
    "",
    r.frames?.length ? `Frames (module offsets, resolve with \`nix run .#symbolize -- report.json\`):\n${fence(r.frames.join(" "))}` : null,
    r.backtrace ? `<details><summary>backtrace</summary>\n\n${fence(clip(r.backtrace, 20000))}\n</details>` : null,
    r.log_tail ? `<details><summary>log</summary>\n\n${fence(clip(r.log_tail, 20000))}\n</details>` : null,
    "",
    `<sub>sig:${sig} · sent by the mesh vst report relay</sub>`,
  ];
  return clip(parts.filter((p) => p !== null).join("\n"), BODY_MAX);
}

async function gh(env, path, init = {}) {
  const res = await fetch(`https://api.github.com${path}`, {
    ...init,
    headers: {
      authorization: `Bearer ${env.GITHUB_TOKEN}`,
      accept: "application/vnd.github+json",
      "user-agent": "mesh-vst-report-relay",
      "x-github-api-version": "2022-11-28",
      ...(init.body ? { "content-type": "application/json" } : {}),
    },
  });
  if (!res.ok) throw new Error(`${res.status} ${await res.text()}`);
  return res.json();
}

export async function file(r, env) {
  const sig = await signature(r);
  const repo = env.REPO;
  if (r.kind !== "bug") {
    const q = encodeURIComponent(`repo:${repo} is:issue is:open label:report "sig:${sig}"`);
    const found = await gh(env, `/search/issues?q=${q}&per_page=1`);
    if (found.items?.length) {
      const issue = found.items[0];
      const c = await gh(env, `/repos/${repo}/issues/${issue.number}/comments`, {
        method: "POST",
        body: JSON.stringify({ body: `Seen again.\n\n${body(r, sig)}` }),
      });
      return { url: c.html_url, issue: issue.number, duplicate: true };
    }
  }
  const title = `[${r.kind}] ${clip(r.message.split("\n")[0], 120)}`;
  const issue = await gh(env, `/repos/${repo}/issues`, {
    method: "POST",
    body: JSON.stringify({ title, body: body(r, sig), labels: ["report", r.kind] }),
  });
  return { url: issue.html_url, issue: issue.number, duplicate: false };
}
