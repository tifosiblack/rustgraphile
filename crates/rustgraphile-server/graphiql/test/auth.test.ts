// Tests for the GraphiQL login helpers (PKCE, login and token request URLs, session expiry).
// Runs with `npm test` from the graphiql directory; no identity provider needed.
import { test } from "node:test";
import assert from "node:assert/strict";
import * as auth from "../src/auth.ts";

test("the S256 challenge matches the RFC 7636 example", async () => {
  const verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
  assert.equal(
    await auth.pkceChallenge(verifier),
    "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
  );
});

test("base64url has no padding and uses the URL-safe alphabet", () => {
  assert.equal(auth.base64Url(new Uint8Array([251, 255])), "-_8");
  assert.equal(auth.base64Url(new Uint8Array([77, 97])), "TWE");
});

test("random strings are URL-safe and differ between calls", () => {
  const a = auth.randomString(32);
  assert.match(a, /^[A-Za-z0-9_-]+$/);
  assert.notEqual(a, auth.randomString(32));
});

test("the login URL keeps the endpoint's own query and sends the PKCE parameters", () => {
  const url = new URL(
    auth.loginUrl({
      authorizationEndpoint: "https://idp.example/authorize?tenant=dev",
      clientId: "graphiql",
      redirectUri: "http://localhost:5678/",
      scope: "openid profile",
      state: "s1",
      challenge: "c1",
    }),
  );
  assert.equal(url.searchParams.get("tenant"), "dev");
  assert.equal(url.searchParams.get("response_type"), "code");
  assert.equal(url.searchParams.get("client_id"), "graphiql");
  assert.equal(url.searchParams.get("redirect_uri"), "http://localhost:5678/");
  assert.equal(url.searchParams.get("scope"), "openid profile");
  assert.equal(url.searchParams.get("state"), "s1");
  assert.equal(url.searchParams.get("code_challenge"), "c1");
  assert.equal(url.searchParams.get("code_challenge_method"), "S256");
});

test("the token request carries the code and the verifier", () => {
  const body = new URLSearchParams(
    auth.tokenRequestBody({
      code: "abc",
      redirectUri: "http://localhost:5678/",
      clientId: "graphiql",
      verifier: "v1",
    }),
  );
  assert.equal(body.get("grant_type"), "authorization_code");
  assert.equal(body.get("code"), "abc");
  assert.equal(body.get("code_verifier"), "v1");
});

test("an expired or missing session yields no token", () => {
  assert.equal(auth.liveToken(null), null);
  assert.equal(auth.liveToken({ token: "t", expiresAt: 1000 }, 2000), null);
  assert.equal(auth.liveToken({ token: "t", expiresAt: 3000 }, 2000), "t");
});

test("a session token is written as the Authorization header and keeps other headers", () => {
  assert.deepEqual(auth.applySessionToken({ "X-Tenant": "dev" }, "t1"), {
    "X-Tenant": "dev",
    Authorization: "Bearer t1",
  });
});

test("a session token replaces an earlier Authorization header in any letter case", () => {
  assert.deepEqual(auth.applySessionToken({ authorization: "Bearer old" }, "t2"), {
    Authorization: "Bearer t2",
  });
});

test("without a session, only a bearer Authorization header is removed", () => {
  assert.deepEqual(auth.applySessionToken({ Authorization: "Bearer old", "X-A": "1" }, null), {
    "X-A": "1",
  });
  assert.deepEqual(auth.applySessionToken({ Authorization: "Basic abc" }, null), {
    Authorization: "Basic abc",
  });
});
