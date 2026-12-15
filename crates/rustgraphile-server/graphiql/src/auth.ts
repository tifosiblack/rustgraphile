// Pure helpers for the OpenID Connect login of the GraphiQL page: PKCE (RFC 7636) and the URLs of the
// authorization code flow. app.ts does the browser work. Nothing here touches the DOM.

/** Unpadded base64url, the encoding PKCE and JWK members use. */
export function base64Url(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

/** A random URL-safe string, for the PKCE verifier and the state parameter. */
export function randomString(byteCount: number): string {
  const bytes = new Uint8Array(byteCount);
  globalThis.crypto.getRandomValues(bytes);
  return base64Url(bytes);
}

/** The S256 code challenge for a verifier. */
export async function pkceChallenge(verifier: string): Promise<string> {
  const digest = await globalThis.crypto.subtle.digest(
    "SHA-256",
    new TextEncoder().encode(verifier),
  );
  return base64Url(new Uint8Array(digest));
}

export interface LoginParams {
  authorizationEndpoint: string;
  clientId: string;
  redirectUri: string;
  scope: string;
  state: string;
  challenge: string;
}

/** The URL that sends the user to the identity provider to log in. */
export function loginUrl({ authorizationEndpoint, clientId, redirectUri, scope, state, challenge }: LoginParams): string {
  const url = new URL(authorizationEndpoint);
  const params = {
    response_type: "code",
    client_id: clientId,
    redirect_uri: redirectUri,
    scope,
    state,
    code_challenge: challenge,
    code_challenge_method: "S256",
  };
  for (const [name, value] of Object.entries(params)) url.searchParams.set(name, value);
  return url.toString();
}

/** The form body that exchanges the authorization code for tokens. */
export function tokenRequestBody({ code, redirectUri, clientId, verifier }: { code: string; redirectUri: string; clientId: string; verifier: string }): string {
  return new URLSearchParams({
    grant_type: "authorization_code",
    code,
    redirect_uri: redirectUri,
    client_id: clientId,
    code_verifier: verifier,
  }).toString();
}

/**
 * The headers with the session's bearer token as Authorization, or without the session's Authorization
 * when there is no token. A header that is not a bearer token (such as one typed by the user) is kept
 * when there is no token.
 */
export function applySessionToken(headers: Record<string, unknown>, token: string | null | undefined): Record<string, unknown> {
  const next = { ...headers };
  const name = Object.keys(next).find((header) => header.toLowerCase() === "authorization");
  if (token) {
    if (name) delete next[name];
    next.Authorization = "Bearer " + token;
    return next;
  }
  if (name && String(next[name]).startsWith("Bearer ")) delete next[name];
  return next;
}

/** The token of a stored session, or null when there is none or it has expired. */
export function liveToken(session: { token?: string | null; expiresAt?: number } | null | undefined, now = Date.now()): string | null {
  if (!session || !session.token || !((session.expiresAt ?? 0) > now)) return null;
  return session.token;
}
