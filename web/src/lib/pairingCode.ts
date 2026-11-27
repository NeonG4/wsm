// Pairing codes look like "ABCD-EFGH": 8 characters from an alphabet without the easily
// confused 0/O and 1/I. Must match CODE_ALPHABET in crates/hub/src/store.rs.

export const CODE_ALPHABET = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789';
export const CODE_LEN = 8;

/** Keep only valid code characters, uppercased, at most 8 of them. */
export function codeChars(raw: string): string {
  // A whole pairing link was pasted: take just its code.
  const fromLink = raw.match(/[?&]code=([^&#\s]+)/i);
  const source = fromLink ? decodeURIComponent(fromLink[1]) : raw;
  let out = '';
  for (const c of source.toUpperCase()) {
    if (CODE_ALPHABET.includes(c)) out += c;
    if (out.length === CODE_LEN) break;
  }
  return out;
}

/** "ABCDE" → "ABCD-E". The dash appears only once a 5th character is typed, so
 *  backspacing past it never fights the formatter. */
export function formatCode(raw: string): string {
  const chars = codeChars(raw);
  return chars.length > 4 ? `${chars.slice(0, 4)}-${chars.slice(4)}` : chars;
}

export function isCompleteCode(code: string): boolean {
  return codeChars(code).length === CODE_LEN;
}
