// Where a capture hook's tokens are kept, and how they are renewed (spec 022
// B-9 to B-11).
//
// The token file (default ~/.aicortex/<client>.token) holds either a bare
// access token, which is sent as it is and never renewed (D-3), or what
// sign-in.mjs wrote: the origin the person signed in to, the hook's client id,
// the access token with its expiry, and the refresh token.
//
// Two rules matter more than the rest. A token goes only to the origin it was
// issued by (B-11). And a refresh token is never presented before it may be
// used, because the identity provider takes that for a theft and ends the
// sign-in (B-10). That moment is measured from when the tokens arrived, so a
// wrong clock on this machine does not move it.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

// The hooks that have a sign-in, and the native client each signs in as.
export const HOOK_CLIENTS = {
  "claude-code": "aicortex-hook-claude-code",
  codex: "aicortex-hook-codex",
};

// Renewal starts this many seconds before the access token expires.
const RENEW_BEFORE = 60;
// Added to the first moment a refresh token may be used.
const MARGIN = 5;
// A lock older than this was left by a process that died.
const LOCK_STALE_MS = 30_000;
const LOCK_WAIT_MS = 4_000;

const now = () => Math.floor(Date.now() / 1000);
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
export const timeout = () => AbortSignal.timeout(Number(process.env.AICORTEX_HOOK_TIMEOUT_MS ?? 5000));

export function home(...parts) {
  return path.join(process.env.AICORTEX_HOME ?? path.join(os.homedir(), ".aicortex"), ...parts);
}

export function tokenFile(client) {
  return process.env.AICORTEX_TOKEN_FILE ?? home(`${client}.token`);
}

// The origin of a deployment's URL; `https`, or loopback (B-11).
export function originOf(url) {
  const parsed = new URL(url);
  // `hostname` keeps the brackets of an IPv6 address.
  const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(parsed.hostname);
  if (parsed.protocol !== "https:" && !(parsed.protocol === "http:" && loopback)) {
    throw new Error("the deployment's URL is not https");
  }
  return parsed.origin;
}

// What the token file holds: { bare }, a signed-in record, or null.
export function readTokens(file) {
  let text;
  try {
    text = fs.readFileSync(file, "utf8").trim();
  } catch {
    return null;
  }
  if (!text) return null;
  if (!text.startsWith("{")) return { bare: text };
  try {
    const stored = JSON.parse(text);
    return typeof stored.origin === "string" && typeof stored.access_token === "string" ? stored : null;
  } catch {
    return null;
  }
}

// Replace the token file in one step, readable by this user alone.
export function writeTokens(file, tokens) {
  fs.mkdirSync(path.dirname(file), { recursive: true, mode: 0o700 });
  const next = `${file}.${process.pid}.tmp`;
  fs.rmSync(next, { force: true });
  try {
    fs.writeFileSync(next, `${JSON.stringify(tokens)}\n`, { mode: 0o600, flag: "wx" });
    fs.renameSync(next, file);
  } catch (error) {
    fs.rmSync(next, { force: true });
    throw error;
  }
}

function claims(token) {
  try {
    return JSON.parse(Buffer.from(token.split(".")[1], "base64url").toString("utf8"));
  } catch {
    return {};
  }
}

// A token response as it is stored. `asked` is when it was asked for, so the
// expiry is never later than the real one; `renew_from` counts from when it
// arrived, so it is never earlier.
export function record(origin, clientId, response, asked) {
  const { iat, nbf } = claims(response.refresh_token ?? "");
  const arrived = now();
  const expires = asked + Number(response.expires_in);
  if (typeof response.access_token !== "string" || !Number.isFinite(expires)) {
    throw new Error("the token response is not usable");
  }
  const wait = Number.isFinite(iat) && Number.isFinite(nbf) ? nbf - iat : Number(response.expires_in);
  return {
    origin,
    client_id: clientId,
    access_token: response.access_token,
    expires_at: expires,
    refresh_token: response.refresh_token,
    renew_from: arrived + Math.max(wait, 0) + MARGIN,
  };
}

export async function postForm(origin, route, form) {
  return fetch(`${origin}/auth/v1${route}`, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams(form).toString(),
    redirect: "error",
    signal: timeout(),
  });
}

async function locked(file, work) {
  const lock = `${file}.lock`;
  const until = Date.now() + LOCK_WAIT_MS;
  for (;;) {
    try {
      fs.closeSync(fs.openSync(lock, "wx", 0o600));
      break;
    } catch (error) {
      if (error.code !== "EEXIST") throw error;
    }
    try {
      if (Date.now() - fs.statSync(lock).mtimeMs > LOCK_STALE_MS) fs.rmSync(lock, { force: true });
    } catch {
      // The holder just finished.
    }
    if (Date.now() > until) throw new Error("another hook is still renewing");
    await sleep(50);
  }
  try {
    return await work();
  } finally {
    fs.rmSync(lock, { force: true });
  }
}

const due = (tokens) => now() >= tokens.expires_at - RENEW_BEFORE;

// The access token to send to `base` for this client, or "" with the reason
// told to `say`. Never throws.
export async function bearer(client, base, say) {
  if (process.env.AICORTEX_ACCESS_TOKEN) return process.env.AICORTEX_ACCESS_TOKEN.trim();
  const file = tokenFile(client);
  const again = `sign in again with sign-in.mjs ${client}`;
  try {
    const held = readTokens(file);
    if (!held) return say("no access token; nothing sent"), "";
    if (held.bare) return held.bare;
    if (held.origin !== originOf(base)) {
      return say("signed in to another deployment; nothing sent"), "";
    }
    if (!due(held)) return held.access_token;
    return await locked(file, async () => {
      // Another hook may have renewed, or signed out, while this one waited.
      const tokens = readTokens(file);
      if (!tokens || tokens.bare || tokens.origin !== held.origin) {
        return say("the sign-in changed; nothing sent"), "";
      }
      if (!due(tokens)) return tokens.access_token;
      if (now() < tokens.renew_from) {
        return now() < tokens.expires_at ? tokens.access_token : (say("too early to renew; nothing sent"), "");
      }
      if (!tokens.refresh_token) return say(`the sign-in ended; ${again}`), "";
      const asked = now();
      const response = await postForm(tokens.origin, "/oidc/token", {
        grant_type: "refresh_token",
        refresh_token: tokens.refresh_token,
        client_id: tokens.client_id,
      });
      if (response.status >= 400 && response.status < 500 && response.status !== 429) {
        return say(`renewal refused with HTTP ${response.status}; ${again}`), "";
      }
      if (!response.ok) return say(`renewal answered HTTP ${response.status}; nothing sent`), "";
      const renewed = record(tokens.origin, tokens.client_id, await response.json(), asked);
      writeTokens(file, renewed);
      return renewed.access_token;
    });
  } catch (error) {
    return say(`no usable token: ${error?.message ?? error}`), "";
  }
}
