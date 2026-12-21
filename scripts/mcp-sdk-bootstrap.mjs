// Spec 021 AC-2: the official TypeScript SDK client completes B-4's bootstrap
// against a running instance: it opens with nothing but the URL, follows the
// 401 to the protected resource metadata, registers itself, is authorized by a
// person with PKCE, then captures a memory and reads it back.
//
//   MCP_URL         the server's MCP endpoint (required)
//   MCP_SDK         the directory holding node_modules/@modelcontextprotocol/sdk
//   PERSON_EMAIL    the person who signs in at the authorization step
//   PERSON_PASSWORD that person's password
//   REGISTRATION_TOKEN  optional: under rahi's `token` registration setting,
//                   the value of `idp registration-token`
//
// The person's sign-in is the one step a browser would show; it is driven
// here through rauthy's own login API (session, proof of work, authorize),
// with the authorization URL exactly as the SDK built it.
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";

const sdkDir = process.env.MCP_SDK ?? process.cwd();
const root = path.join(sdkDir, "node_modules/@modelcontextprotocol/sdk");
const load = (file) => import(pathToFileURL(path.join(root, "dist/esm", file)).href);
const { Client } = await load("client/index.js");
const { StreamableHTTPClientTransport } = await load("client/streamableHttp.js");
const { UnauthorizedError } = await load("client/auth.js");
const version = JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8")).version;

const url = new URL(process.env.MCP_URL);
const redirectUrl = "http://127.0.0.1:53682/callback";
const trace = [];
const log = (step, detail) => {
  trace.push({ step, ...detail });
  console.error(`${step}: ${JSON.stringify(detail)}`);
};

// Record every request the SDK makes, so the run shows the bootstrap steps.
// REGISTRATION_TOKEN, when set, is presented to the registration endpoint
// only: rahi's `token` setting, where an operator hands it over in advance.
const registrationToken = process.env.REGISTRATION_TOKEN;
const fetchTraced = async (input, init) => {
  const href = typeof input === "string" ? input : input.url ?? String(input);
  const target = new URL(href);
  // Only to the instance's own origin: the token never follows metadata that
  // points registration somewhere else.
  if (registrationToken && target.origin === url.origin && target.pathname.endsWith("/clients_dyn")) {
    const headers = new Headers(init?.headers);
    headers.set("authorization", `Bearer ${registrationToken}`);
    init = { ...init, headers };
  }
  const response = await fetch(input, init);
  const auth = new Headers(init?.headers).has("authorization");
  log("http", {
    method: init?.method ?? "GET",
    path: target.pathname,
    status: response.status,
    bearer: auth,
    challenge: response.headers.get("www-authenticate") ?? undefined,
  });
  return response;
};

let authorizationUrl;
const store = {};
const provider = {
  get redirectUrl() {
    return redirectUrl;
  },
  get clientMetadata() {
    return {
      client_name: "aicortex-ac2-sdk-client",
      redirect_uris: [redirectUrl],
      grant_types: ["authorization_code", "refresh_token"],
      response_types: ["code"],
      token_endpoint_auth_method: "none",
    };
  },
  clientInformation: () => store.client,
  saveClientInformation: (info) => {
    store.client = info;
    log("registered", { client_id: info.client_id, alg: info.id_token_signed_response_alg ?? info.access_token_signed_response_alg });
  },
  tokens: () => store.tokens,
  saveTokens: (tokens) => {
    store.tokens = tokens;
    log("tokens", { token_type: tokens.token_type, scope: tokens.scope, expires_in: tokens.expires_in });
  },
  redirectToAuthorization: (target) => {
    authorizationUrl = new URL(target);
    log("authorize", {
      endpoint: `${authorizationUrl.origin}${authorizationUrl.pathname}`,
      scope: authorizationUrl.searchParams.get("scope"),
      resource: authorizationUrl.searchParams.get("resource"),
      pkce: authorizationUrl.searchParams.get("code_challenge_method"),
    });
  },
  // A fresh state per authorization, checked on the callback below.
  state: () => {
    store.state = crypto.randomBytes(16).toString("base64url");
    return store.state;
  },
  saveCodeVerifier: (verifier) => {
    store.verifier = verifier;
  },
  codeVerifier: () => store.verifier,
};

const leadingZeroBits = (bytes) => {
  let bits = 0;
  for (const byte of bytes) {
    if (byte === 0) {
      bits += 8;
      continue;
    }
    bits += Math.clz32(byte) - 24;
    break;
  }
  return bits;
};
// Rauthy's difficulty is small (single digits to low teens of bits); a
// challenge outside 1..32 bits is refused rather than searched without end.
const solvePow = (challenge) => {
  const difficulty = Number(challenge.split(":")[1]);
  if (!Number.isInteger(difficulty) || difficulty < 1 || difficulty > 32) {
    throw new Error(`the proof of work challenge states no usable difficulty: ${challenge}`);
  }
  for (let counter = 0; counter < 2 ** 36; counter += 1) {
    const attempt = `${challenge}${counter}`;
    if (leadingZeroBits(crypto.createHash("sha256").update(attempt).digest()) >= difficulty) {
      return attempt;
    }
  }
  throw new Error("the proof of work counter space ran out");
};

// The person signs in at the authorization endpoint the SDK chose.
const personSignsIn = async (target) => {
  const base = `${target.origin}/auth/v1`;
  const session = await fetch(`${base}/oidc/session`, { method: "POST" });
  if (!session.ok) throw new Error(`POST /oidc/session answered ${session.status}`);
  const cookie = session.headers
    .getSetCookie()
    .map((line) => line.split(";")[0])
    .join("; ");
  if (!cookie) throw new Error("the session set no cookie");
  const { csrf_token: csrf } = await session.json();
  const pow = await fetch(`${base}/pow`, { method: "POST" });
  if (!pow.ok) throw new Error(`POST /pow answered ${pow.status}`);
  const challenge = (await pow.text()).trim();
  const param = (name) => target.searchParams.get(name) ?? undefined;
  const body = {
    email: process.env.PERSON_EMAIL,
    password: process.env.PERSON_PASSWORD,
    pow: solvePow(challenge),
    client_id: param("client_id"),
    redirect_uri: param("redirect_uri"),
    scopes: (param("scope") ?? "openid").split(" "),
  };
  for (const name of ["state", "nonce", "code_challenge", "code_challenge_method", "resource"]) {
    if (param(name) !== undefined) body[name] = param(name);
  }
  const answer = await fetch(`${base}/oidc/authorize`, {
    method: "POST",
    redirect: "manual",
    headers: { cookie, "x-csrf-token": csrf, "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  // Rauthy's JSON login answers 202 with the callback in Location; a 3xx
  // carrying it is accepted as well, and anything else is a refusal.
  const location = answer.headers.get("location");
  if (answer.status >= 400 || !location) {
    throw new Error(`POST /oidc/authorize answered ${answer.status}: ${await answer.text()}`);
  }
  const callback = new URL(location, target);
  if (!store.state || callback.searchParams.get("state") !== store.state) {
    throw new Error("the callback's state is not the one this client sent");
  }
  log("signed-in", { callback: `${callback.origin}${callback.pathname}` });
  return callback.searchParams.get("code");
};

const transportFor = () =>
  new StreamableHTTPClientTransport(url, { authProvider: provider, fetch: fetchTraced });

let client = new Client({ name: "aicortex-ac2-sdk-client", version: "1" });
let transport = transportFor();
try {
  await client.connect(transport);
  throw new Error("the server accepted an anonymous client; B-4 expects a 401 challenge");
} catch (error) {
  if (!(error instanceof UnauthorizedError) || !authorizationUrl) throw error;
}
const code = await personSignsIn(authorizationUrl);
await transport.finishAuth(code);

client = new Client({ name: "aicortex-ac2-sdk-client", version: "1" });
transport = transportFor();
await client.connect(transport);
const text = (result) => JSON.parse(result.content[0].text);
const tools = (await client.listTools()).tools.map((tool) => tool.name);
const note = `an sdk client remembers ${Date.now()}`;
const captured = await client.callTool({
  name: "capture",
  arguments: { candidates: [{ kind: "observation", text: note }] },
});
if (captured.isError) throw new Error(`capture failed: ${JSON.stringify(captured.content)}`);
const id = text(captured).results[0].id;
const fetched = await client.callTool({ name: "fetch", arguments: { id } });
const body = fetched.structuredContent ?? text(fetched);
await client.close();
const framed = typeof body.framing === "string" && body.memories.some((m) => m.includes(note));
const evidence = {
  sdk: `@modelcontextprotocol/sdk ${version}`,
  node: process.version,
  protocol: transport.protocolVersion ?? null,
  tools,
  id,
  fetchIsError: fetched.isError === true,
  framed,
};
console.log(JSON.stringify(evidence));
// AC-2 is the memory read back, framed as untrusted (019); anything less fails.
if (evidence.fetchIsError || !framed) {
  console.error("the captured memory did not come back framed through fetch");
  process.exit(4);
}
