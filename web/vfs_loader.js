const GOLDSRC_LAYERS = new Set([
  'cstrike',
  'cstrike_hd',
  'cstrike_downloads',
  'cstrike_addon',
  'cstrike_lv',
  'valve',
  'valve_hd',
  'valve_addon',
  'valve_lv',
  'platform',
  'mods',
  'localization'
]);

const GOLDSRC_CONTENT_SUBDIRS = new Set([
  'maps',
  'models',
  'sprites',
  'sound',
  'gfx',
  'resource',
  'overviews',
  'media',
  'addons',
  'cl_dlls',
  'dlls',
  'events',
  'classes'
]);

const IGNORED_DIRS = new Set(['.git', 'node_modules', '__macosx']);

export const ALLOWED_EXT = new Set([
  'bsp', 'wad', 'mdl', 'spr', 'wav', 'mp3', 'tga', 'bmp', 'res', 'txt', 'cfg', 'sc', 'lst', 'vdf', 'db',
  'ttf', 'fon', 'nav', 'rc', 'scr', 'dem', 'gam', 'ini', 'amxx', 'py', 'wasm', 'csmod', 'zip'
]);

const DB_NAME = 'cs16-rs-assets-v1';
const STORE_NAME = 'files';
const OPFS_ROOT_DIR = 'cs16-rs-assets-v1';
const IDB_BATCH_SIZE = 32;

function splitSegments(relPath) {
  return String(relPath || '')
    .replace(/\\/g, '/')
    .split('/')
    .filter((s) => s.length > 0 && s !== '.');
}

function hasUnsafeSegment(segments) {
  return segments.some((s) => s === '..' || s.includes('\0') || s.includes(':'));
}

export function inferGoldSrcLayer(dirName) {
  const lower = String(dirName || '').trim().toLowerCase();
  if (GOLDSRC_LAYERS.has(lower)) return lower;
  if (lower.startsWith('valve')) return 'valve';
  if (lower.startsWith('platform')) return 'platform';
  if (lower.startsWith('cstrike_hd')) return 'cstrike_hd';
  if (lower.startsWith('cstrike_downloads')) return 'cstrike_downloads';
  if (lower.startsWith('mods')) return 'mods';
  return 'cstrike';
}

export function normalizeMountedPath(relPath, inferredLayer = null) {
  const segments = splitSegments(relPath);
  if (segments.length === 0 || hasUnsafeSegment(segments)) return null;
  if (segments.some((s) => IGNORED_DIRS.has(s.toLowerCase()))) return null;

  const hasLayer = segments.some((s) => GOLDSRC_LAYERS.has(s.toLowerCase()));
  if (hasLayer) {
    return segments.join('/');
  }
  if (!inferredLayer) {
    return segments.join('/');
  }
  // If the first segment is a non-layer wrapper folder (e.g. picked custom folder `MyCS16/models/...`
  // where `models` is a GoldSrc subdir, or `MyCS16/decals.wad`), strip the wrapper and prefix the
  // inferred GoldSrc layer so `cs-vfs` mounts it cleanly without nesting `mycs16/` into the VFS key.
  const firstLower = segments[0].toLowerCase();
  if (segments.length >= 2 && !GOLDSRC_CONTENT_SUBDIRS.has(firstLower)) {
    return `${inferredLayer}/${segments.slice(1).join('/')}`;
  }
  return `${inferredLayer}/${segments.join('/')}`;
}

export function wantsAsset(relPath) {
  const segments = splitSegments(relPath);
  if (segments.length === 0 || hasUnsafeSegment(segments)) return false;
  if (segments.some((s) => IGNORED_DIRS.has(s.toLowerCase()))) return false;
  const filename = segments[segments.length - 1].toLowerCase();
  const dot = filename.lastIndexOf('.');
  if (dot < 0) return false;
  return ALLOWED_EXT.has(filename.slice(dot + 1));
}

function isZipPath(relPath) {
  return String(relPath || '').toLowerCase().endsWith('.zip');
}

function hasAnyGoldSrcLayerPath(paths) {
  for (const p of paths) {
    const segs = splitSegments(p);
    if (segs.some((s) => GOLDSRC_LAYERS.has(s.toLowerCase()))) {
      return true;
    }
  }
  return false;
}

export const MAX_VFS_ZIP_ENTRIES = 32768;
export const MAX_VFS_ZIP_BYTES = 512 * 1024 * 1024;

async function inflateRawBytes(compressed, maxBytes = MAX_VFS_ZIP_BYTES) {
  if (typeof DecompressionStream !== 'function') {
    throw new Error('DecompressionStream is unavailable in this browser');
  }
  const ds = new DecompressionStream('deflate-raw');
  const writer = ds.writable.getWriter();
  writer.write(compressed).catch(() => {});
  writer.close().catch(() => {});
  const reader = ds.readable.getReader();
  const chunks = [];
  let total = 0;
  try {
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      if (value && value.byteLength > 0) {
        total += value.byteLength;
        if (total > maxBytes) {
          await reader.cancel().catch(() => {});
          throw new Error(`ZIP uncompressed payload exceeds cap (${maxBytes} bytes)`);
        }
        chunks.push(value);
      }
    }
  } finally {
    try {
      reader.releaseLock();
    } catch {}
  }
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return out;
}

function findZipEocd(view) {
  const len = view.byteLength;
  if (len < 22) return -1;
  const minOff = Math.max(0, len - 22 - 0xffff);
  for (let i = len - 22; i >= minOff; i -= 1) {
    if (view.getUint32(i, true) === 0x06054b50) {
      return i;
    }
  }
  return -1;
}

/**
 * Extracts entries from a ZIP archive (Stored method 0 and Deflate method 8) with path-traversal
 * checks and GoldSrc layer inference. Calls `onFile(normPath, bytes)` for each accepted asset.
 */
export async function mountFromZipBytes(zipBytes, zipName, onFile, onProgress, fallbackWasmZip = null) {
  const u8 = zipBytes instanceof Uint8Array ? zipBytes : new Uint8Array(zipBytes);
  const view = new DataView(u8.buffer, u8.byteOffset, u8.byteLength);
  const eocdPos = findZipEocd(view);
  if (eocdPos < 0) {
    throw new Error(`Invalid ZIP archive: ${zipName || 'archive.zip'}`);
  }

  const entryCount = view.getUint16(eocdPos + 10, true);
  if (entryCount > MAX_VFS_ZIP_ENTRIES) {
    throw new Error(
      `ZIP archive exceeds max entry count (${entryCount} > ${MAX_VFS_ZIP_ENTRIES}): ${zipName || 'archive.zip'}`
    );
  }
  const cdSize = view.getUint32(eocdPos + 12, true);
  const cdOffset = view.getUint32(eocdPos + 16, true);
  const cdEnd = cdOffset + cdSize;
  if (cdEnd > eocdPos) {
    throw new Error(`Truncated ZIP central directory: ${zipName || 'archive.zip'}`);
  }

  const decoder = new TextDecoder('utf-8', { fatal: false });
  const records = [];
  let declaredBytes = 0;
  let cursor = cdOffset;
  for (let i = 0; i < entryCount; i += 1) {
    if (cursor + 46 > cdEnd || view.getUint32(cursor, true) !== 0x02014b50) {
      throw new Error('Corrupted ZIP central directory entry');
    }
    const method = view.getUint16(cursor + 10, true);
    const compSize = view.getUint32(cursor + 20, true);
    const uncompSize = view.getUint32(cursor + 24, true);
    const nameLen = view.getUint16(cursor + 28, true);
    const extraLen = view.getUint16(cursor + 30, true);
    const commentLen = view.getUint16(cursor + 32, true);
    const localOff = view.getUint32(cursor + 42, true);

    const nameStart = cursor + 46;
    const nameEnd = nameStart + nameLen;
    cursor = nameEnd + extraLen + commentLen;
    if (cursor > cdEnd) {
      throw new Error('Truncated ZIP entry metadata');
    }
    const rawName = decoder.decode(u8.subarray(nameStart, nameEnd)).replace(/\\/g, '/');
    if (rawName.endsWith('/')) continue;
    declaredBytes += uncompSize;
    if (uncompSize > MAX_VFS_ZIP_BYTES || declaredBytes > MAX_VFS_ZIP_BYTES) {
      throw new Error(
        `ZIP archive exceeds max uncompressed byte cap (${MAX_VFS_ZIP_BYTES} bytes): ${zipName || 'archive.zip'}`
      );
    }
    records.push({ rawName, method, compSize, uncompSize, localOff });
  }

  const zipStem = String(zipName || 'cstrike').replace(/\.zip$/i, '');
  const hasLayer = hasAnyGoldSrcLayerPath(records.map((r) => r.rawName));
  const inferredLayer = hasLayer ? null : inferGoldSrcLayer(zipStem);
  const mounted = [];
  let scanned = 0;
  let extractedBytes = 0;

  for (const rec of records) {
    if (!wantsAsset(rec.rawName) || isZipPath(rec.rawName)) continue;
    const normPath = normalizeMountedPath(rec.rawName, inferredLayer);
    if (!normPath) continue;

    if (rec.localOff + 30 > cdOffset || view.getUint32(rec.localOff, true) !== 0x04034b50) {
      throw new Error(`Corrupted ZIP local header for ${rec.rawName}`);
    }
    const lhNameLen = view.getUint16(rec.localOff + 26, true);
    const lhExtraLen = view.getUint16(rec.localOff + 28, true);
    const dataStart = rec.localOff + 30 + lhNameLen + lhExtraLen;
    const dataEnd = dataStart + rec.compSize;
    if (dataEnd > cdOffset) {
      throw new Error(`Truncated ZIP entry data for ${rec.rawName}`);
    }
    const remainingBudget = MAX_VFS_ZIP_BYTES - extractedBytes;
    if (rec.uncompSize > remainingBudget) {
      throw new Error(
        `ZIP archive exceeds max uncompressed byte cap (${MAX_VFS_ZIP_BYTES} bytes): ${zipName || 'archive.zip'}`
      );
    }
    const payload = u8.subarray(dataStart, dataEnd);
    let data;
    if (rec.method === 0) {
      if (payload.byteLength > remainingBudget) {
        throw new Error(
          `ZIP archive exceeds max uncompressed byte cap (${MAX_VFS_ZIP_BYTES} bytes): ${zipName || 'archive.zip'}`
        );
      }
      data = payload.slice();
    } else if (rec.method === 8) {
      try {
        data = await inflateRawBytes(payload, remainingBudget);
      } catch (err) {
        if (err && /exceeds.*cap/i.test(String(err.message || ''))) {
          throw err;
        }
        if (typeof fallbackWasmZip === 'function') {
          const count = await fallbackWasmZip(u8);
          if (onProgress) onProgress(count, 'complete');
          return mounted;
        }
        throw err;
      }
    } else {
      continue;
    }

    extractedBytes += data.byteLength;
    if (extractedBytes > MAX_VFS_ZIP_BYTES) {
      throw new Error(
        `ZIP archive exceeds max uncompressed byte cap (${MAX_VFS_ZIP_BYTES} bytes): ${zipName || 'archive.zip'}`
      );
    }

    await onFile(normPath, data);
    mounted.push({ path: normPath, bytes: data });
    scanned += 1;
    if (onProgress && scanned % 25 === 0) {
      onProgress(scanned, normPath);
    }
  }

  if (onProgress) onProgress(scanned, 'complete');
  return mounted;
}

export async function mountFromZipFile(file, onFile, onProgress, fallbackWasmZip = null) {
  const bytes = new Uint8Array(await file.arrayBuffer());
  return mountFromZipBytes(bytes, file.name, onFile, onProgress, fallbackWasmZip);
}

export async function mountFromDirectoryPicker(onFile, onProgress, fallbackWasmZip = null) {
  if (typeof window.showDirectoryPicker !== 'function') {
    throw new Error('File System Access API (showDirectoryPicker) is unavailable in this browser');
  }
  const dirHandle = await window.showDirectoryPicker({ mode: 'read' });
  const rootName = dirHandle.name || 'cstrike';
  const rootIsLayer = GOLDSRC_LAYERS.has(rootName.toLowerCase());

  // Inspect immediate subdirectories to detect whether the user picked Half-Life/ (containing
  // cstrike/valve/) or picked a single game directory directly (even if renamed).
  let hasChildLayer = false;
  if (!rootIsLayer) {
    for await (const entry of dirHandle.values()) {
      if (entry.kind === 'directory' && GOLDSRC_LAYERS.has(entry.name.toLowerCase())) {
        hasChildLayer = true;
        break;
      }
    }
  }
  const inferredLayer = rootIsLayer || hasChildLayer ? null : inferGoldSrcLayer(rootName);

  const mounted = [];
  let scanned = 0;

  async function walk(handle, prefix) {
    for await (const entry of handle.values()) {
      if (entry.kind === 'directory' && IGNORED_DIRS.has(entry.name.toLowerCase())) {
        continue;
      }
      const path = prefix ? `${prefix}/${entry.name}` : entry.name;
      if (entry.kind === 'directory') {
        await walk(entry, path);
      } else if (entry.kind === 'file' && wantsAsset(path)) {
        const file = await entry.getFile();
        const bytes = new Uint8Array(await file.arrayBuffer());
        if (isZipPath(path)) {
          const inner = await mountFromZipBytes(bytes, entry.name, onFile, onProgress, fallbackWasmZip);
          mounted.push(...inner);
          scanned += inner.length;
        } else {
          const normPath = normalizeMountedPath(path, inferredLayer);
          if (!normPath) continue;
          await onFile(normPath, bytes);
          mounted.push({ path: normPath, bytes });
          scanned += 1;
          if (onProgress && scanned % 25 === 0) {
            onProgress(scanned, normPath);
          }
        }
      }
    }
  }

  await walk(dirHandle, rootName);
  if (onProgress) onProgress(scanned, 'complete');
  return mounted;
}

export async function mountFromFileList(fileList, onFile, onProgress, fallbackWasmZip = null) {
  const files = [...(fileList || [])];
  const rawPaths = files.map((f) => f.webkitRelativePath || f.name);
  const hasLayer = hasAnyGoldSrcLayerPath(rawPaths);
  const firstSeg = rawPaths.length > 0 ? splitSegments(rawPaths[0])[0] || 'cstrike' : 'cstrike';
  const inferredLayer = hasLayer ? null : inferGoldSrcLayer(firstSeg);

  const mounted = [];
  let scanned = 0;
  for (const file of files) {
    const rawPath = file.webkitRelativePath || file.name;
    if (!wantsAsset(rawPath)) continue;
    const bytes = new Uint8Array(await file.arrayBuffer());
    if (isZipPath(rawPath)) {
      const inner = await mountFromZipBytes(bytes, file.name, onFile, onProgress, fallbackWasmZip);
      mounted.push(...inner);
      scanned += inner.length;
      continue;
    }
    const normPath = normalizeMountedPath(rawPath, inferredLayer);
    if (!normPath) continue;
    await onFile(normPath, bytes);
    mounted.push({ path: normPath, bytes });
    scanned += 1;
    if (onProgress && scanned % 25 === 0) {
      onProgress(scanned, normPath);
    }
  }
  if (onProgress) onProgress(scanned, 'complete');
  return mounted;
}

export async function mountFromDropEvent(event, onFile, onProgress, fallbackWasmZip = null) {
  const items = [...(event.dataTransfer?.items || [])];
  const entries = [];
  for (const item of items) {
    if (typeof item.webkitGetAsEntry === 'function') {
      const entry = item.webkitGetAsEntry();
      if (entry) entries.push(entry);
    }
  }
  if (entries.length === 0) {
    return mountFromFileList(event.dataTransfer?.files || [], onFile, onProgress, fallbackWasmZip);
  }

  const collected = [];

  async function collectEntry(entry, prefix) {
    if (entry.isDirectory && IGNORED_DIRS.has(entry.name.toLowerCase())) return;
    const path = prefix ? `${prefix}/${entry.name}` : entry.name;
    if (entry.isFile) {
      if (!wantsAsset(path)) return;
      const file = await new Promise((res, rej) => entry.file(res, rej));
      collected.push({ path, file });
    } else if (entry.isDirectory) {
      const reader = entry.createReader();
      while (true) {
        const batch = await new Promise((res, rej) => reader.readEntries(res, rej));
        if (!batch || batch.length === 0) break;
        for (const child of batch) {
          await collectEntry(child, path);
        }
      }
    }
  }

  for (const entry of entries) {
    await collectEntry(entry, '');
  }

  const hasLayer = hasAnyGoldSrcLayerPath(collected.map((c) => c.path));
  const firstSeg = collected.length > 0 ? splitSegments(collected[0].path)[0] || 'cstrike' : 'cstrike';
  const inferredLayer = hasLayer ? null : inferGoldSrcLayer(firstSeg);

  const mounted = [];
  let scanned = 0;
  for (const item of collected) {
    const bytes = new Uint8Array(await item.file.arrayBuffer());
    if (isZipPath(item.path)) {
      const inner = await mountFromZipBytes(bytes, item.file.name, onFile, onProgress, fallbackWasmZip);
      mounted.push(...inner);
      scanned += inner.length;
      continue;
    }
    const normPath = normalizeMountedPath(item.path, inferredLayer);
    if (!normPath) continue;
    await onFile(normPath, bytes);
    mounted.push({ path: normPath, bytes });
    scanned += 1;
    if (onProgress && scanned % 25 === 0) {
      onProgress(scanned, normPath);
    }
  }
  if (onProgress) onProgress(scanned, 'complete');
  return mounted;
}

// --- OPFS (Origin Private File System) primary cache with IndexedDB fallback ---

async function getOpfsAssetsDir(create = false) {
  if (
    typeof navigator === 'undefined' ||
    !navigator.storage ||
    typeof navigator.storage.getDirectory !== 'function'
  ) {
    return null;
  }
  try {
    const root = await navigator.storage.getDirectory();
    return await root.getDirectoryHandle(OPFS_ROOT_DIR, { create });
  } catch {
    return null;
  }
}

async function writeOpfsFile(rootDir, relPath, bytes) {
  const segs = splitSegments(relPath);
  if (segs.length === 0 || hasUnsafeSegment(segs)) return;
  let dir = rootDir;
  for (let i = 0; i < segs.length - 1; i += 1) {
    dir = await dir.getDirectoryHandle(segs[i], { create: true });
  }
  const fileHandle = await dir.getFileHandle(segs[segs.length - 1], { create: true });
  const writable = await fileHandle.createWritable();
  try {
    await writable.write(bytes);
    await writable.close();
  } catch (err) {
    try {
      await writable.abort();
    } catch {}
    throw err;
  }
}

async function cacheAssetsInOpfs(entries) {
  const rootDir = await getOpfsAssetsDir(true);
  if (!rootDir) return false;
  for (const item of entries) {
    await writeOpfsFile(rootDir, item.path, item.bytes);
  }
  return true;
}

async function hydrateAssetsFromOpfs(onFile, onProgress) {
  const rootDir = await getOpfsAssetsDir(false);
  if (!rootDir) return 0;
  let total = 0;

  async function walkOpfs(dirHandle, prefix) {
    for await (const [name, handle] of dirHandle.entries()) {
      const path = prefix ? `${prefix}/${name}` : name;
      if (handle.kind === 'directory') {
        await walkOpfs(handle, path);
      } else if (handle.kind === 'file') {
        const file = await handle.getFile();
        const bytes = new Uint8Array(await file.arrayBuffer());
        await onFile(path, bytes);
        total += 1;
        if (onProgress && total % 50 === 0) {
          onProgress(total, path);
        }
      }
    }
  }

  await walkOpfs(rootDir, '');
  if (total > 0 && onProgress) onProgress(total, 'cached (OPFS)');
  return total;
}

async function clearOpfsAssets() {
  if (
    typeof navigator === 'undefined' ||
    !navigator.storage ||
    typeof navigator.storage.getDirectory !== 'function'
  ) {
    return;
  }
  try {
    const root = await navigator.storage.getDirectory();
    await root.removeEntry(OPFS_ROOT_DIR, { recursive: true });
  } catch {
    // Ignore when OPFS directory does not exist or is unavailable.
  }
}

function openDb() {
  return new Promise((resolve, reject) => {
    if (typeof indexedDB === 'undefined') {
      reject(new Error('IndexedDB unavailable'));
      return;
    }
    const req = indexedDB.open(DB_NAME, 1);
    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains(STORE_NAME)) {
        db.createObjectStore(STORE_NAME, { keyPath: 'path' });
      }
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

export async function cacheAssetsInDb(entries) {
  if (!entries || entries.length === 0) return;
  try {
    if (await cacheAssetsInOpfs(entries)) {
      return;
    }
  } catch {
    // Fall through to chunked IndexedDB fallback if OPFS fails or lacks permissions.
  }

  const db = await openDb();
  try {
    for (let i = 0; i < entries.length; i += IDB_BATCH_SIZE) {
      const slice = entries.slice(i, i + IDB_BATCH_SIZE);
      await new Promise((resolve, reject) => {
        const tx = db.transaction(STORE_NAME, 'readwrite');
        const store = tx.objectStore(STORE_NAME);
        for (const item of slice) {
          store.put({ path: item.path, bytes: item.bytes });
        }
        tx.oncomplete = () => resolve();
        tx.onerror = () => reject(tx.error);
      });
    }
  } finally {
    db.close();
  }
}

export async function hydrateAssetsFromDb(onFile, onProgress) {
  try {
    const opfsCount = await hydrateAssetsFromOpfs(onFile, onProgress);
    if (opfsCount > 0) {
      return opfsCount;
    }
  } catch {
    // Fall back to IndexedDB if OPFS hydration fails.
  }

  let db;
  try {
    db = await openDb();
  } catch {
    return 0;
  }
  const count = await new Promise((resolve, reject) => {
    const tx = db.transaction(STORE_NAME, 'readonly');
    const store = tx.objectStore(STORE_NAME);
    const req = store.openCursor();
    let total = 0;
    req.onsuccess = () => {
      const cursor = req.result;
      if (cursor) {
        const { path, bytes } = cursor.value;
        onFile(path, bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes));
        total += 1;
        if (onProgress && total % 50 === 0) onProgress(total, path);
        cursor.continue();
      } else {
        resolve(total);
      }
    };
    req.onerror = () => reject(req.error);
  });
  db.close();
  if (onProgress) onProgress(count, 'cached');
  return count;
}

export async function clearAssetDb() {
  await clearOpfsAssets();
  try {
    const db = await openDb();
    await new Promise((resolve, reject) => {
      const tx = db.transaction(STORE_NAME, 'readwrite');
      tx.objectStore(STORE_NAME).clear();
      tx.oncomplete = () => resolve();
      tx.onerror = () => reject(tx.error);
    });
    db.close();
  } catch {
    // Ignore when IndexedDB is unavailable in private windows.
  }
}
