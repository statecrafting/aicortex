// The one place a capture hook's rules live (spec 022 B-4, B-8).
//
// Each client's hook.mjs turns that client's own payload into a list of
// session events and calls `runHook`. Everything below that line is shared:
// which events may produce a memory, how a durable item is recognised, the
// request that is sent, and the promise that a failure never reaches the
// client (B-4, FR-004).
//
//   AICORTEX_URL           the deployment's public URL (the served snippet fills it in)
//   AICORTEX_ACCESS_TOKEN  a bearer token for this client, or
//   AICORTEX_TOKEN_FILE    a file holding one, or what sign-in.mjs stored
//                          (default ~/.aicortex/<client>.token; see tokens.mjs)
//   AICORTEX_CAPTURE=off   turns automatic capture off
//   AICORTEX_HOOK_LOG      where each run says what it did (default ~/.aicortex/hook.log)
//
// A session event is { event, role, text }. Only event "message" with role
// "user" or "assistant" can produce a memory. Tool calls, tool output, plugin
// and server activity, and system messages are never read for content. That
// is the structural filter of B-8; no model is asked anything.
import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { bearer, home, timeout } from "./tokens.mjs";

// The labels a durable item is written under, and the kind each names (011 B-4).
export const LABELS = {
  preference: "preference",
  correction: "correction",
  decision: "decision",
  commitment: "task",
  remember: "fact",
};

const LINE = /^\s*(?:[-*]\s+)?(preference|correction|decision|commitment|remember)\s*:\s*(\S.*?)\s*$/i;
const MAX_TEXT = 2000;
const MAX_LOG_BYTES = 1024 * 1024;

export function extract(events) {
  const found = [];
  const seen = new Set();
  for (const item of events) {
    if (item?.event !== "message" || (item.role !== "user" && item.role !== "assistant")) continue;
    if (typeof item.text !== "string") continue;
    for (const line of item.text.split(/\r?\n/)) {
      const match = LINE.exec(line);
      if (!match) continue;
      const kind = LABELS[match[1].toLowerCase()];
      const text = match[2].slice(0, MAX_TEXT);
      const key = `${kind}\u0000${text}`;
      if (seen.has(key)) continue;
      seen.add(key);
      found.push({ kind, text });
    }
  }
  return found;
}

export function buildRequest(client, session, items) {
  return {
    candidates: items.map(({ kind, text }) => ({
      kind,
      text,
      source: { system: client, external_id: session },
    })),
  };
}

// One line for each run: counts and fixed words, never the text of a memory.
// A full log is moved aside once, so the two files stay small.
export function record(message) {
  try {
    const file = process.env.AICORTEX_HOOK_LOG ?? home("hook.log");
    fs.mkdirSync(path.dirname(file), { recursive: true });
    if ((fs.statSync(file, { throwIfNoEntry: false })?.size ?? 0) > MAX_LOG_BYTES) fs.renameSync(file, `${file}.1`);
    fs.appendFileSync(file, `${new Date().toISOString()} aicortex-capture ${message}\n`);
  } catch {
    // The log is best effort; a hook that cannot log still must not fail.
  }
}

// What the deployment did with the items, from its answer. The answer is not
// trusted: only counts and one short code of it reach the log.
async function outcome(response) {
  const answer = parseJson(await response.text());
  if (!response.ok) {
    const known = typeof answer?.code === "string" && /^[a-z_]{1,64}$/.test(answer.code);
    const code = known ? ` (${answer.code})` : "";
    return `capture answered HTTP ${response.status}${code}`;
  }
  const verdicts = ["admit", "quarantine", "refuse"];
  if (!Array.isArray(answer?.results) || !answer.results.every((one) => verdicts.includes(one?.verdict))) {
    return "sent, but the answer could not be read";
  }
  const count = (test) => answer.results.filter(test).length;
  const stored = count((one) => one?.verdict === "admit" && !one.merged);
  const known = count((one) => one?.verdict !== "refuse" && one?.merged === true);
  const held = count((one) => one?.verdict === "quarantine" && !one.merged);
  const refused = count((one) => one?.verdict === "refuse");
  const again = response.headers.get("idempotent-replayed") === "true" ? " again, and this was the first answer" : "";
  return `sent ${answer.results.length}${again}: ${stored} stored, ${known} already there, ${held} waiting for review, ${refused} refused`;
}

export async function runHook({ client, session, events }) {
  try {
    if ((process.env.AICORTEX_CAPTURE ?? "").toLowerCase() === "off") return;
    const items = extract(events);
    if (items.length === 0) {
      const read = events.filter((item) => item?.event === "message").length;
      return record(`${client}: nothing to send: no line in ${read} messages begins with a label such as "Decision:"`);
    }
    const base = (process.env.AICORTEX_URL ?? "").replace(/\/+$/, "");
    if (!base) return record(`${client}: AICORTEX_URL is not set; nothing sent`);
    const token = await bearer(client, base, (why) => record(`${client}: ${why}`));
    if (!token) return;
    const body = JSON.stringify(buildRequest(client, session, items));
    const response = await fetch(`${base}/api/v1/capture`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${token}`,
        "idempotency-key": crypto.createHash("sha256").update(`${client}\n${session}\n${body}`).digest("hex"),
      },
      body,
      redirect: "error",
      signal: timeout(),
    });
    record(`${client}: ${await outcome(response)}`);
  } catch (error) {
    record(`${client}: capture failed: ${error?.message ?? error}`);
  }
}

export async function readStdin() {
  const chunks = [];
  for await (const chunk of process.stdin) chunks.push(chunk);
  return Buffer.concat(chunks).toString("utf8");
}

// Parse JSON without ever throwing: a hook given something unreadable sends nothing.
export function parseJson(text) {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

export function message(role, text) {
  return { event: "message", role, text };
}
