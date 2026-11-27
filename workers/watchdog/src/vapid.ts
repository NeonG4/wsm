// VAPID (RFC 8292) for payload-less pushes, using the Worker's built-in WebCrypto.
// Kept free of Worker-only APIs so it can be tested under Node.

export interface Vapid {
  /** Raw 32-byte private scalar, base64url. */
  private: string;
  /** Uncompressed 65-byte public key, base64url. */
  public: string;
  /** Contact for push services ("https://…" or "mailto:…"). */
  subject: string;
}

const enc = new TextEncoder();

export function b64url(data: ArrayBuffer | Uint8Array | string): string {
  const bytes = typeof data === 'string' ? enc.encode(data) : new Uint8Array(data);
  let bin = '';
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

export function fromB64url(s: string): Uint8Array {
  const pad = '='.repeat((4 - (s.length % 4)) % 4);
  const bin = atob((s + pad).replace(/-/g, '+').replace(/_/g, '/'));
  return Uint8Array.from(bin, (c) => c.charCodeAt(0));
}

/** The `Authorization` header value for one push endpoint. */
export async function vapidAuthorization(endpoint: string, vapid: Vapid, nowSecs = Math.floor(Date.now() / 1000)) {
  const pub = fromB64url(vapid.public);
  if (pub.length !== 65 || pub[0] !== 4) throw new Error('bad VAPID public key');
  const key = await crypto.subtle.importKey(
    'jwk',
    { kty: 'EC', crv: 'P-256', d: vapid.private, x: b64url(pub.slice(1, 33)), y: b64url(pub.slice(33, 65)), ext: true },
    { name: 'ECDSA', namedCurve: 'P-256' },
    false,
    ['sign'],
  );
  const header = b64url(JSON.stringify({ typ: 'JWT', alg: 'ES256' }));
  const claims = b64url(JSON.stringify({ aud: new URL(endpoint).origin, exp: nowSecs + 12 * 3600, sub: vapid.subject }));
  // WebCrypto ECDSA signatures are raw r||s, exactly what JWT ES256 wants.
  const sig = await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, key, enc.encode(`${header}.${claims}`));
  return `vapid t=${header}.${claims}.${b64url(sig)}, k=${vapid.public}`;
}

/** Send a push with no payload. The app's service worker shows "hub unreachable" for these. */
export async function pushEmpty(endpoint: string, vapid: Vapid): Promise<number> {
  const res = await fetch(endpoint, {
    method: 'POST',
    headers: {
      Authorization: await vapidAuthorization(endpoint, vapid),
      TTL: String(24 * 3600),
      Urgency: 'high',
      'Content-Length': '0',
    },
  });
  return res.status;
}
