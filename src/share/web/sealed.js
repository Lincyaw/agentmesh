// One fresh key per message. Only the IV and authenticated ciphertext go to the server.
function encode(bytes) {
  let text = '';
  for (let i = 0; i < bytes.length; i += 8192) {
    text += String.fromCharCode(...bytes.subarray(i, i + 8192));
  }
  return btoa(text).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
}

function decode(text) {
  return Uint8Array.from(atob(text.replaceAll('-', '+').replaceAll('_', '/')), c => c.charCodeAt(0));
}

export async function seal(text) {
  const plaintext = new TextEncoder().encode(text);
  if (plaintext.length > 768000) throw new Error('加密消息最多 750 KiB。');
  const key = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt']);
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const encrypted = await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, key, plaintext);
  const secret = encode(new Uint8Array(await crypto.subtle.exportKey('raw', key)));
  return { secret, content: `${encode(iv)}.${encode(new Uint8Array(encrypted))}` };
}

export async function unseal(content, secret) {
  const key = await crypto.subtle.importKey('raw', decode(secret), 'AES-GCM', false, ['decrypt']);
  const [iv, ciphertext] = content.split('.');
  const bytes = await crypto.subtle.decrypt({ name: 'AES-GCM', iv: decode(iv) }, key, decode(ciphertext));
  return new TextDecoder().decode(bytes);
}
