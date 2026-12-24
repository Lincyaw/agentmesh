const CHUNK = 4 * 1024 * 1024;
export const randomId = () => Array.from(crypto.getRandomValues(new Uint8Array(16)),
  n => n.toString(16).padStart(2, '0')).join('');

// Names, timestamps and sizes are not file identities. Hash one slice at a time
// so resuming after a reload never requires loading the entire file into memory.
async function fingerprint(file) {
  const hashes = new Uint8Array(32 * Math.ceil(file.size / CHUNK));
  for (let i = 0; i < file.size; i += CHUNK) {
    const slice = await file.slice(i, i + CHUNK).arrayBuffer();
    hashes.set(new Uint8Array(await crypto.subtle.digest('SHA-256', slice)), 32 * (i / CHUNK));
  }
  const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', hashes));
  return btoa(String.fromCharCode(...digest));
}

export async function uploadFile(entry, api, used) {
  const { file, progress } = entry;
  if (!entry.id && file.size > CHUNK && crypto.subtle) {
    progress.removeAttribute('value');
    const key = `agentmesh.upload:${await fingerprint(file)}`;
    if (!used.has(key)) {
      entry.key = key;
      try { entry.id = sessionStorage.getItem(key); } catch { /* In-memory only. */ }
    }
  }
  if (entry.key) used.add(entry.key);
  let offset = 0;
  if (entry.id) {
    try {
      ({ offset } = await api(`/api/blobs/${entry.id}`));
    } catch (error) {
      if (error.status !== 409) throw error;
      entry.id = null; // Already published in another tab.
    }
  }
  if (!entry.id) {
    entry.id = randomId();
    if (entry.key) {
      try { sessionStorage.setItem(entry.key, entry.id); } catch { /* In-memory only. */ }
    }
  }
  if (!Number.isSafeInteger(offset) || offset < 0 || offset > file.size) {
    throw new Error('无法恢复上传进度');
  }
  progress.value = offset;
  while (offset < file.size || file.size === 0) {
    const part = file.slice(offset, offset + CHUNK);
    const ack = await api(`/api/blobs/${entry.id}?offset=${offset}`, 'PUT', part);
    if (ack.offset !== offset + part.size) throw new Error('上传进度不一致');
    progress.value = offset = ack.offset;
    if (!file.size) {
      progress.value = 1;
      break;
    }
  }
  return { id: entry.id, name: file.name, size: file.size };
}
