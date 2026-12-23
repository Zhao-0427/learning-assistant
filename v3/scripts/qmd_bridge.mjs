// QMD 2.9.0 薄桥接：模块必须由本机配置明确指定，禁止自动解析或下载依赖。
import { isAbsolute, resolve, relative } from 'node:path';
import { pathToFileURL, fileURLToPath } from 'node:url';
import { existsSync, statSync } from 'node:fs';
const nativeFetch = globalThis.fetch;
let store;
try {
  const endpoint = new URL(process.env.QMD_MODEL_ENDPOINT);
  if (endpoint.protocol !== 'http:' || endpoint.hostname !== '127.0.0.1' || !endpoint.port || endpoint.username || endpoint.password) throw Error();
  globalThis.fetch = (input, init = {}) => {
    const url = new URL(input instanceof Request ? input.url : input);
    if (url.origin !== endpoint.origin || url.username || url.password) throw Error('非回环请求已拒绝');
    return nativeFetch(input, { ...init, redirect: 'error' });
  };
  const modulePath = process.env.QMD_MODULE_PATH || '';
  let moduleUrl;
  if (modulePath.startsWith('file:')) {
    moduleUrl = pathToFileURL(fileURLToPath(modulePath)).href;
  } else {
    if (!isAbsolute(modulePath)) throw Error();
    moduleUrl = pathToFileURL(modulePath).href;
  }
  let input = '';
  for await (const chunk of process.stdin) input += chunk;
  const request = JSON.parse(input);
  if (!['refresh', 'query'].includes(request.operation) || typeof request.collection !== 'string') throw Error();
  const dbPath = resolve(process.env.QMD_INDEX_PATH);
  const config = { collections: { [request.collection]: { path: resolve(process.env.QMD_CORPUS_PATH), pattern: '**/*.md' } },
    models: { embed: `${endpoint.href.replace(/\/$/, '')}#bge-m3`, embedOptions: { apiKeyEnv: 'QMD_API_KEY', revision: process.env.QMD_MODEL_REVISION } } };
  // 抑制 SDK 控制台日志，stdout 严格保留给单份 JSON 回执。
  console.log = console.warn = console.error = console.info = () => {};
  if (request.operation === 'query' && (!existsSync(dbPath) || !statSync(dbPath).isFile() || !statSync(dbPath).size)) throw Error();
  const { createStore } = await import(moduleUrl);
  store = await createStore({ dbPath, config });
  let receipt;
  if (request.operation === 'refresh') {
    const update = await store.update();
    if (update.skipped !== 0 || (update.errors !== undefined && update.errors !== 0)) throw Error();
    const embed = await store.embed();
    if (embed.errors !== 0) throw Error();
    const db = store.internal.db;
    const checks = db.prepare('PRAGMA quick_check').all();
    if (checks.length !== 1 || checks[0].quick_check !== 'ok') throw Error();
    if (db.prepare(`SELECT 1 FROM documents d
      LEFT JOIN content_vectors cv ON cv.hash=d.hash
      LEFT JOIN vector_collection_ids ci ON ci.name=d.collection
      LEFT JOIN vector_rows r ON r.collection_id=ci.id AND r.hash=cv.hash AND r.seq=cv.seq
      LEFT JOIN vectors_by_collection v ON v.rowid=r.id AND v.collection_id=ci.id
      WHERE d.collection=? AND d.active=1 AND (v.embedding IS NULL OR length(v.embedding)=0)
      LIMIT 1`).get(request.collection)) throw Error();
    const paths = db.prepare('SELECT path FROM documents WHERE collection = ? AND active = 1')
      .all(request.collection).map(row => row.path).sort();
    if (!paths.length || !Array.isArray(request.paths) || paths.length !== request.paths.length ||
        new Set(paths).size !== paths.length || JSON.stringify(paths) !== JSON.stringify(request.paths.sort())) throw Error();
    receipt = { ok: true, action: 'refresh', index_path: dbPath, skipped: 0, errors: 0, indexed_docs: paths.length, paths };
  } else {
    if (typeof request.query !== 'string' || !Number.isInteger(request.limit) || request.limit < 1 || request.limit > 3) throw Error();
    const rows = await store.searchVector(request.query, { limit: request.limit, collection: request.collection, signal: AbortSignal.timeout(5000) });
    const candidates = rows.map(({ filepath, hash, chunkPos }) => {
      if (typeof filepath !== 'string' || typeof hash !== 'string' || !Number.isInteger(chunkPos) || chunkPos < 0) throw Error();
      // 原生 SDK 使用 qmd://collection/path；桥接只转换当前集合内的路径。
      const prefix = `qmd://${request.collection}/`;
      if (!filepath.startsWith(prefix)) throw Error();
      const corpus = resolve(process.env.QMD_CORPUS_PATH);
      if (!/^[a-f0-9]{64}\.md$/.test(filepath.slice(prefix.length))) throw Error();
      const target = resolve(corpus, filepath.slice(prefix.length));
      const rel = relative(corpus, target);
      if (rel.startsWith('..') || isAbsolute(rel)) throw Error();
      return { filepath: target, hash, chunkPos };
    });
    receipt = { ok: true, action: 'query', candidates };
  }
  await store.close();
  store = undefined;
  process.stdout.write(JSON.stringify(receipt));
} catch {
  process.stderr.write('QMD 桥接失败\n');
  process.exitCode = 1;
} finally {
  if (store) { try { await store.close(); } catch { process.exitCode = 1; } }
}

