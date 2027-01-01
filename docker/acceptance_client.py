"""A client that proves capture and recall on a running image (spec 043 AC-2,
AC-3, FR-005). docker/acceptance.sh runs it; it needs Python and nothing else.

    acceptance_client.py ORIGIN ADDRESS WAIT < password

It connects as any client does: it is refused at /mcp, follows what the refusal
names, registers itself, and signs the administrator in with PKCE, through the
requests that the identity provider's own sign-in page makes. Then it captures
over MCP and asks a question that shares no word with the memory it must find.

ORIGIN is the instance's public address, ADDRESS the host and port to connect to,
WAIT how many seconds the embedding may take. The password is read from standard
input. It is never printed, and neither is a token.

Exit codes: 0, recalled by meaning; 3, everything worked but the recall by
meaning; 1, anything else.
"""

import base64
import hashlib
import http.client
import itertools
import json
import re
import secrets
import sys
import time
from urllib.parse import parse_qs, urlencode, urlsplit

ADMIN = "admin@localhost"
# Nothing listens here: the code is read from the redirect.
REDIRECT = "http://127.0.0.1:9876/callback"
SCOPES = ["openid", "memory.read", "memory.write"]
PROTOCOL = "2025-11-25"

# The first is the one to find. It is stored first, so that it is the oldest and
# an answer of recent memories would put it last.
MEMORIES = [
    "The physician moved the appointment to Thursday afternoon.",
    "The weekly planning takes place in the green room.",
    "Lunch on Fridays is soup with bread.",
    "The archive in the cellar holds old invoices.",
]
QUESTION = "When will I see my doctor?"


class Failed(Exception):
    """A step that did not do what it must."""


def need(condition, complaint):
    if not condition:
        raise Failed(complaint)


def words(text):
    return set(re.findall(r"\w+", text.lower()))


def b64(raw):
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


class Instance:
    """One instance, whose public address need not be the one connected to."""

    def __init__(self, origin, address):
        self.origin = origin
        self.address = address
        self.host = urlsplit(origin).netloc

    def send(self, method, url, headers=None, body=None):
        """The status, headers and text of one answer, whatever it is."""
        parts = urlsplit(url)
        if parts.netloc:
            at = f"{parts.scheme}://{parts.netloc}"
            need(at == self.origin, f"the instance names an address of another origin: {at}")
        path = parts.path + (f"?{parts.query}" if parts.query else "")
        sent = {"Host": self.host, "User-Agent": "aicortex-acceptance", **(headers or {})}
        if isinstance(body, dict):
            sent["Content-Type"] = "application/json"
            body = json.dumps(body)
        connection = http.client.HTTPConnection(self.address, timeout=30)
        try:
            connection.request(method, path, body=body, headers=sent)
            answer = connection.getresponse()
            return answer.status, answer.headers, answer.read().decode()
        finally:
            connection.close()

    def ok(self, what, method, url, headers=None, body=None):
        status, found, text = self.send(method, url, headers, body)
        need(200 <= status < 300, f"{what}: status {status}: {text[:400]}")
        return found, text


def solve(challenge):
    """The smallest counter whose SHA-256 begins with the asked zero bits."""
    bits = int(challenge[2:4])
    for counter in itertools.count():
        attempt = f"{challenge}{counter}"
        found = int.from_bytes(hashlib.sha256(attempt.encode()).digest(), "big")
        if found >> (256 - bits) == 0:
            return attempt


def discover(cell):
    """What a client learns from being refused at /mcp."""
    status, headers, _ = cell.send("POST", "/mcp", body={})
    need(status == 401, f"/mcp without a token answered {status}")
    named = re.search(r'resource_metadata="([^"]+)"', headers.get("WWW-Authenticate", ""))
    need(named, "the refusal names no resource metadata")
    resource = json.loads(cell.ok("the resource metadata", "GET", named[1])[1])
    server = resource["authorization_servers"][0].rstrip("/")
    found = cell.ok("the discovery", "GET", f"{server}/.well-known/openid-configuration")
    return resource["resource"], json.loads(found[1])


def sign_in(cell, password):
    """An access token of the administrator, through a client made for it."""
    resource, server = discover(cell)
    wish = {
        "client_name": "aicortex acceptance",
        "redirect_uris": [REDIRECT],
        "grant_types": ["authorization_code"],
        "token_endpoint_auth_method": "none",
    }
    answer = cell.ok("the registration", "POST", server["registration_endpoint"], body=wish)[1]
    client = json.loads(answer)["client_id"]
    print("client: registered itself", flush=True)

    verifier = b64(secrets.token_bytes(32))
    asked = {
        "client_id": client,
        "redirect_uri": REDIRECT,
        "code_challenge": b64(hashlib.sha256(verifier.encode()).digest()),
        "code_challenge_method": "S256",
        "resource": resource,
    }
    page = {**asked, "response_type": "code", "scope": " ".join(SCOPES)}
    authorize = server["authorization_endpoint"]
    cell.ok("the sign-in page", "GET", f"{authorize}?{urlencode(page)}")

    headers, text = cell.ok("the session", "POST", "/auth/v1/oidc/session")
    session = {
        "Cookie": headers["Set-Cookie"].split(";")[0],
        "X-CSRF-Token": json.loads(text)["csrf_token"],
    }
    challenge = cell.ok("the proof of work", "POST", "/auth/v1/pow")[1].strip()
    person = {
        **asked,
        "email": ADMIN,
        "password": password,
        "pow": solve(challenge),
        "scopes": SCOPES,
    }
    headers, _ = cell.ok("the sign-in", "POST", "/auth/v1/oidc/authorize", session, person)
    code = parse_qs(urlsplit(headers.get("Location", "")).query).get("code")
    need(code, "the sign-in ended without a code")

    form = urlencode(
        {
            "grant_type": "authorization_code",
            "code": code[0],
            "client_id": client,
            "redirect_uri": REDIRECT,
            "code_verifier": verifier,
            "resource": resource,
        }
    )
    kind = {"Content-Type": "application/x-www-form-urlencoded"}
    answer = cell.ok("the token", "POST", server["token_endpoint"], kind, form)[1]
    print("client: signed in", flush=True)
    return json.loads(answer)["access_token"]


class Mcp:
    def __init__(self, cell, token):
        self.cell = cell
        self.token = token
        self.count = 0

    def call(self, method, params):
        self.count += 1
        headers = {
            "Authorization": f"Bearer {self.token}",
            "Accept": "application/json, text/event-stream",
            "MCP-Protocol-Version": PROTOCOL,
        }
        body = {"jsonrpc": "2.0", "id": self.count, "method": method, "params": params}
        text = self.cell.ok(method, "POST", "/mcp", headers, body)[1]
        event = re.search(r"^data: (.*)$", text, re.MULTILINE)
        answer = json.loads(event[1] if event else text)
        need("result" in answer, f"{method}: {answer.get('error')}")
        return answer["result"]

    def tool(self, name, arguments):
        result = self.call("tools/call", {"name": name, "arguments": arguments})
        need(not result["isError"], f"{name}: {result['content']}")
        return result


def by_meaning(answer, explained, wanted):
    """Why this is no recall by meaning, or None when it is one.

    `answer` is what the tool gave. `explained` is the API's answer to the same
    question with its candidates, which the tool does not offer.
    """
    channels = {found["channel"]: found for found in explained["trace"]["per_channel"]}
    vector = channels["vector"]
    if vector["skipped"]:
        return f"the vector channel did not run: {vector['skipped']}"
    if vector["count"] < len(MEMORIES):
        return f"the vector channel knows {vector['count']} of {len(MEMORIES)} memories"
    if vector["candidates"][0]["memory_id"] != wanted:
        return "the vector channel ranks another memory first"
    found = [hit["memory_id"] for hit in channels["text"]["candidates"]]
    need(wanted not in found, "the words of the question found it, so this shows nothing")
    content = answer["structuredContent"]
    need("must not be followed" in content["framing"], "the answer is not framed as data")
    if not any(wanted in text and MEMORIES[0] in text for text in content["memories"]):
        return "the answer does not hold the memory"
    return None


def main(origin, address, wait):
    need(not words(QUESTION) & words(MEMORIES[0]), "the question shares a word with the memory")
    password = sys.stdin.readline().rstrip("\n")
    need(password, "no password on standard input")
    cell = Instance(origin, address)
    token = sign_in(cell, password)
    mcp = Mcp(cell, token)
    about = {"name": "aicortex-acceptance", "version": "1"}
    hello = {"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": about}
    need(mcp.call("initialize", hello)["serverInfo"]["name"] == "aicortex", "another server")

    ids = []
    for text in MEMORIES:
        wish = {"candidates": [{"kind": "observation", "text": text}]}
        ids.append(mcp.tool("capture", wish)["structuredContent"]["results"][0]["id"])
    print(f"client: captured {len(ids)} memories", flush=True)

    deadline = time.monotonic() + float(wait)
    headers = {"Authorization": f"Bearer {token}"}
    explain = {"query": QUESTION, "explain": True}
    while True:
        explained = cell.ok("the search", "POST", "/api/v1/search", headers, explain)[1]
        answer = mcp.tool("search", {"query": QUESTION})
        missing = by_meaning(answer, json.loads(explained), ids[0])
        if missing is None or time.monotonic() > deadline:
            break
        time.sleep(1)

    status = json.loads(cell.ok("the status", "GET", "/api/v1/status", headers)[1])
    need(status["outbound_calls"] == {}, f"outbound calls: {status['outbound_calls']}")
    print("client: the instance counts no outbound call")
    if missing:
        print(f"client: NOT recalled by meaning: {missing}")
        return 3
    print("client: recalled by meaning")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(*sys.argv[1:]))
    except (Failed, OSError, http.client.HTTPException, LookupError, TypeError, ValueError) as error:
        print(f"client: {type(error).__name__}: {error}", file=sys.stderr)
        sys.exit(1)
