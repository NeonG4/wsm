// Face ID (WebAuthn passkey) for risky actions. The hub verifies every check.

import { hub } from './hub.svelte';

function toB64u(buf: ArrayBuffer): string {
  let bin = '';
  for (const b of new Uint8Array(buf)) bin += String.fromCharCode(b);
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

function fromB64u(s: string): Uint8Array<ArrayBuffer> {
  const pad = '='.repeat((4 - (s.length % 4)) % 4);
  const bin = atob((s + pad).replace(/-/g, '+').replace(/_/g, '/'));
  const out = new Uint8Array(new ArrayBuffer(bin.length));
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

export interface FaceIdStatus {
  registered: boolean;
  credential_id: string | null;
  verified_secs_left: number | null;
}

export function faceIdSupported() {
  return typeof window.PublicKeyCredential !== 'undefined';
}

export async function faceIdStatus() {
  return hub.api<FaceIdStatus>('/api/faceid');
}

async function challenge() {
  return fromB64u((await hub.api<{ challenge: string }>('/api/faceid/challenge', { method: 'POST' })).challenge);
}

/** Create this phone's passkey. Call from a tap. */
export async function registerFaceId() {
  const name = hub.settings.deviceName ?? 'iPhone';
  const cred = (await navigator.credentials.create({
    publicKey: {
      rp: { name: 'Workstation Manager', id: location.hostname },
      user: { id: new TextEncoder().encode(hub.settings.deviceId ?? name), name, displayName: name },
      challenge: await challenge(),
      pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
      authenticatorSelection: { authenticatorAttachment: 'platform', userVerification: 'required', residentKey: 'discouraged' },
      attestation: 'none',
      timeout: 60_000,
    },
  })) as PublicKeyCredential | null;
  if (!cred) throw new Error('Face ID was cancelled.');
  const response = cred.response as AuthenticatorAttestationResponse;
  await hub.api('/api/faceid/register', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ client_data: toB64u(response.clientDataJSON), attestation_object: toB64u(response.attestationObject) }),
  });
}

/** Prove it's you. Call from a tap. */
export async function verifyFaceId() {
  const status = await faceIdStatus();
  if (!status.registered || !status.credential_id) throw new Error('Face ID isn’t set up on this phone.');
  const cred = (await navigator.credentials.get({
    publicKey: {
      challenge: await challenge(),
      rpId: location.hostname,
      allowCredentials: [{ type: 'public-key', id: fromB64u(status.credential_id) }],
      userVerification: 'required',
      timeout: 60_000,
    },
  })) as PublicKeyCredential | null;
  if (!cred) throw new Error('Face ID was cancelled.');
  const response = cred.response as AuthenticatorAssertionResponse;
  await hub.api('/api/faceid/verify', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      client_data: toB64u(response.clientDataJSON),
      authenticator_data: toB64u(response.authenticatorData),
      signature: toB64u(response.signature),
    }),
  });
}

/**
 * The "Confirm with Face ID" sheet. iOS only shows the Face ID prompt from a direct tap, so when
 * the hub asks for a check we show a sheet and run the check from its button.
 */
class FaceIdPrompt {
  open = $state(false);
  error = $state<string | null>(null);
  busy = $state(false);
  #resolve: ((ok: boolean) => void) | null = null;

  /** Ask for a check; resolves true once verified, false if the user cancels. */
  request(): Promise<boolean> {
    this.error = null;
    this.open = true;
    return new Promise((resolve) => {
      this.#resolve?.(false);
      this.#resolve = resolve;
    });
  }

  async confirm() {
    this.busy = true;
    this.error = null;
    try {
      await verifyFaceId();
      this.#finish(true);
    } catch (e) {
      this.error = e instanceof Error ? e.message : 'Face ID didn’t work.';
    } finally {
      this.busy = false;
    }
  }

  cancel() {
    this.#finish(false);
  }

  #finish(ok: boolean) {
    this.open = false;
    this.#resolve?.(ok);
    this.#resolve = null;
  }
}

export const faceIdPrompt = new FaceIdPrompt();
hub.onFaceIdNeeded = () => faceIdPrompt.request();
