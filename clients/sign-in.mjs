// Sign a capture hook in or out (spec 022 B-9).
//
//   node sign-in.mjs <client> <the deployment's URL>
//   node sign-in.mjs --out <client>
//
// Signing in asks for a device code, shows the address and the code to approve
// in a browser, and stores the tokens in the client's token file. Signing out
// ends this hook's sign-in and no other. No token is ever printed.
import fs from "node:fs";
import { HOOK_CLIENTS, originOf, postForm, readTokens, record, timeout, tokenFile, writeTokens } from "./tokens.mjs";

const SCOPE = "memory.read memory.write";

class Refused extends Error {}
const refuse = (why) => {
  throw new Refused(why);
};
const sleep = (seconds) => new Promise((resolve) => setTimeout(resolve, seconds * 1000));
const json = async (response) => {
  try {
    return (await response.json()) ?? {};
  } catch {
    return {};
  }
};

async function signIn(client, url) {
  const origin = originOf(url);
  const clientId = HOOK_CLIENTS[client];
  const asked = await postForm(origin, "/oidc/device", { client_id: clientId, scope: SCOPE });
  if (!asked.ok) refuse(`the deployment refused to start a sign-in (HTTP ${asked.status})`);
  const grant = await json(asked);
  const page = grant.verification_uri_complete ?? grant.verification_uri;
  // The person is sent only to the deployment they named, and nothing odd
  // reaches the terminal.
  if (typeof page !== "string" || !URL.canParse(page) || new URL(page).origin !== origin) {
    refuse("the deployment named a sign-in page elsewhere");
  }
  if (!/^[A-Za-z0-9-]{4,64}$/.test(grant.user_code ?? "") || typeof grant.device_code !== "string") {
    refuse("the deployment's answer is not a device code");
  }
  console.log(`Open ${new URL(page).href}\nand approve the code ${grant.user_code} for ${clientId}.`);

  let interval = Math.max(Number(grant.interval) || 5, 0.1);
  const until = Date.now() + (Number(grant.expires_in) || 300) * 1000;
  while (Date.now() < until) {
    await sleep(interval);
    const at = Math.floor(Date.now() / 1000);
    const answer = await postForm(origin, "/oidc/token", {
      grant_type: "urn:ietf:params:oauth:grant-type:device_code",
      device_code: grant.device_code,
      client_id: clientId,
    });
    const body = await json(answer);
    if (answer.ok) {
      if (typeof body.refresh_token !== "string") refuse("the deployment gave no way to renew");
      const file = tokenFile(client);
      writeTokens(file, record(origin, clientId, body, at));
      console.log(`Signed in. The tokens are in ${file}.`);
      return;
    }
    if (body.error === "slow_down") interval += 5;
    else if (body.error === "access_denied") refuse("the sign-in was denied");
    else if (body.error === "expired_token") refuse("the code expired or was refused; start again");
    else if (body.error !== "authorization_pending") refuse(`the sign-in failed (HTTP ${answer.status})`);
  }
  refuse("the code expired; start again");
}

async function signOut(client) {
  const file = tokenFile(client);
  const tokens = readTokens(file);
  if (!tokens) refuse(`${client} is not signed in`);
  if (tokens.bare) refuse(`${file} holds a token this command did not store`);
  if (tokens.refresh_token) {
    const answer = await postForm(tokens.origin, "/oidc/token/revoke", {
      token: tokens.refresh_token,
      token_type_hint: "refresh_token",
      client_id: tokens.client_id,
    });
    if (!answer.ok) {
      refuse(`the deployment did not end the sign-in (HTTP ${answer.status}); remove the device on your account page`);
    }
  }
  fs.rmSync(file, { force: true });
  // The access token would still be good until it expires; end it as well. The
  // sign-in is over by now, so a failure here is said and is no reason to stop.
  let ended = false;
  try {
    const answer = await fetch(`${tokens.origin}/session/token/revoke`, {
      method: "POST",
      headers: { authorization: `Bearer ${tokens.access_token}` },
      redirect: "error",
      signal: timeout(),
    });
    ended = answer.ok || answer.status === 401;
  } catch {
    // The request failed: a network error, a timeout or a redirect.
  }
  console.log(ended ? "Signed out." : "Signed out. The last access token stays valid until it expires.");
}

const args = process.argv.slice(2);
const out = args[0] === "--out";
const [client, url] = out ? args.slice(1) : args;
try {
  if (!Object.hasOwn(HOOK_CLIENTS, client ?? "")) {
    refuse(`name a client with a sign-in: ${Object.keys(HOOK_CLIENTS).join(", ")}`);
  }
  if (out) await signOut(client);
  else if (url ?? process.env.AICORTEX_URL) await signIn(client, url ?? process.env.AICORTEX_URL);
  else refuse("name the deployment's URL");
} catch (error) {
  console.error(error instanceof Refused ? error.message : `the sign-in failed: ${error?.message ?? error}`);
  process.exitCode = 1;
}
