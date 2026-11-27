// Verifies the Worker's VAPID JWT with Node's own crypto: a key pair made the way the hub
// stores it (raw base64url), signed by vapid.ts, checked independently.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { generateKeyPairSync, verify } from 'node:crypto';
import { build } from 'esbuild';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

async function loadVapid() {
  const out = await build({ entryPoints: [fileURLToPath(new URL('../src/vapid.ts', import.meta.url))], bundle: true, format: 'esm', write: false, platform: 'neutral' });
  const dir = mkdtempSync(join(tmpdir(), 'vapid-'));
  const file = join(dir, 'vapid.mjs');
  writeFileSync(file, out.outputFiles[0].text);
  return import(pathToFileURL(file).href);
}

test('JWT verifies with the public key and has the right claims', async () => {
  const { vapidAuthorization, b64url, fromB64url } = await loadVapid();
  const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
  const jwk = privateKey.export({ format: 'jwk' });
  const pubRaw = publicKey.export({ format: 'der', type: 'spki' }).subarray(-65);
  const vapid = { private: jwk.d, public: b64url(pubRaw), subject: 'https://example.com' };

  const header = await vapidAuthorization('https://web.push.apple.com/QGx/abc', vapid, 1_700_000_000);
  const m = header.match(/^vapid t=([^.]+)\.([^.]+)\.([^,]+), k=(.+)$/);
  assert.ok(m, header);
  const [, h, c, s, k] = m;
  assert.equal(k, vapid.public);
  const claims = JSON.parse(Buffer.from(fromB64url(c)).toString());
  assert.equal(claims.aud, 'https://web.push.apple.com');
  assert.equal(claims.sub, 'https://example.com');
  assert.equal(claims.exp, 1_700_000_000 + 12 * 3600);

  const ok = verify('sha256', Buffer.from(`${h}.${c}`), { key: publicKey, dsaEncoding: 'ieee-p1363' }, Buffer.from(fromB64url(s)));
  assert.ok(ok, 'signature verifies');
});
