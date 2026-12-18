// rusearch 搜尋網站的 Worker。
//
// 路徑（`/api/x` 和 leansearch 的 `/x` 都可以）：
//   GET /                      搜尋頁（HTML，不用 JavaScript）：?q=…&offset=…&boost=…
//   GET /api/search            ?q=…&n=10&offset=0&mode=auto|and|or&boost=stars=0.3
//   GET /api/doc               ?id=…
//   GET /api/stats
//   GET /api/export            ?q=…&max=1000&boost=stars（JSONL，leansearch-export/1）
//   GET /health                純文字 ok
//
// 索引包：有 R2 綁定 INDEX 時讀 env.INDEX_KEY（預設 index.pack），否則用 src/index.bin。

import wasmModule from './rusearch.wasm';
import bundledPack from './index.bin';

const ERR = 0x80000000;
const enc = new TextEncoder();
const dec = new TextDecoder();

let engine = null; // { e: wasm exports, loadedAt, source }
let loading = null;

async function getEngine(env) {
  if (engine) return engine;
  if (!loading) {
    loading = (async () => {
      let bytes;
      let source;
      if (env.INDEX) {
        const key = env.INDEX_KEY || 'index.pack';
        const obj = await env.INDEX.get(key);
        if (!obj) throw new Error(`R2 裡沒有 ${key}`);
        bytes = new Uint8Array(await obj.arrayBuffer());
        source = `r2:${key}`;
      } else {
        bytes = new Uint8Array(bundledPack);
        source = 'bundled';
      }
      if (bytes.length === 0) throw new Error('沒有索引包：先跑 build.sh，或設定 R2 綁定 INDEX');
      const instance = await WebAssembly.instantiate(wasmModule, {});
      const e = instance.exports;
      const t0 = Date.now();
      call(e, e.load(...put(e, bytes)));
      engine = { e, source, loadMs: Date.now() - t0 };
      return engine;
    })().catch((err) => {
      loading = null;
      throw err;
    });
  }
  return loading;
}

function put(e, bytes) {
  const p = e.alloc(bytes.length);
  new Uint8Array(e.memory.buffer, p, bytes.length).set(bytes);
  return [p, bytes.length];
}

/** 上一個呼叫的結果字串；錯誤時丟出。 */
function call(e, r) {
  const s = dec.decode(new Uint8Array(e.memory.buffer, e.out_ptr(), e.out_len()));
  if ((r & ERR) !== 0 || r === -0x80000000 || r < 0) {
    let msg = s;
    try {
      msg = JSON.parse(s).error;
    } catch {}
    throw new HttpError(400, msg);
  }
  return s;
}

class HttpError extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

const API_HEADERS = {
  'access-control-allow-origin': '*',
  'cache-control': 'public, max-age=60',
};

function json(text, status = 200) {
  return new Response(text, {
    status,
    headers: { 'content-type': 'application/json; charset=utf-8', ...API_HEADERS },
  });
}

function int(v, def, min, max) {
  if (v === null || v === '') return def;
  const n = Number(v);
  if (!Number.isInteger(n) || n < min) throw new HttpError(400, `參數不對：${v}`);
  return Math.min(n, max);
}

function doSearch(e, p) {
  const req = {
    q: p.get('q') ?? '',
    n: int(p.get('n'), 10, 0, 100),
    offset: int(p.get('offset'), 0, 0, 10000),
    mode: p.get('mode') ?? '',
    boost: p.get('boost') ?? '',
  };
  return call(e, e.search(...put(e, enc.encode(JSON.stringify(req)))));
}

async function handle(request, env) {
  const url = new URL(request.url);
  if (request.method === 'OPTIONS') {
    return new Response(null, {
      status: 204,
      headers: { ...API_HEADERS, 'access-control-allow-methods': 'GET, HEAD, OPTIONS' },
    });
  }
  if (request.method !== 'GET' && request.method !== 'HEAD') {
    throw new HttpError(405, '只接受 GET、HEAD');
  }
  const path = url.pathname.replace(/^\/api(?=\/)/, '').replace(/\/+$/, '') || '/';
  const p = url.searchParams;
  if (path === '/health') return new Response('ok', { headers: { 'content-type': 'text/plain' } });

  const { e, source, loadMs } = await getEngine(env);
  switch (path) {
    case '/':
      return page(e, p, env);
    case '/search':
      return json(doSearch(e, p));
    case '/doc': {
      const id = p.get('id');
      if (!id) throw new HttpError(400, '要有 id');
      const s = call(e, e.doc(...put(e, enc.encode(id))));
      if (s === 'null') throw new HttpError(404, `沒有 id 為 ${id} 的文件`);
      return json(s);
    }
    case '/stats': {
      const s = JSON.parse(call(e, e.stats()));
      return json(JSON.stringify({ ...s, source, loadMs }));
    }
    case '/export': {
      const req = {
        q: p.get('q') ?? '',
        max: int(p.get('max'), 1000, 0, 100000),
        boost: p.get('boost') ?? '',
      };
      const s = call(e, e.export(...put(e, enc.encode(JSON.stringify(req)))));
      return new Response(s, {
        headers: { 'content-type': 'application/x-ndjson; charset=utf-8', ...API_HEADERS },
      });
    }
    default:
      throw new HttpError(404, `沒有這個路徑：${url.pathname}`);
  }
}

// ---- 搜尋頁 ----

function esc(s) {
  return String(s ?? '').replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
}

/** 摘要裡 rusearch 用【】標出命中的詞。 */
function mark(s) {
  return esc(s).replace(/【/g, '<mark>').replace(/】/g, '</mark>');
}

function safeUrl(u) {
  return /^https?:\/\//i.test(u ?? '') ? u : null;
}

const CSS = `
body{font:16px/1.55 system-ui,"Noto Sans TC","PingFang TC",sans-serif;max-width:46rem;margin:2rem auto;padding:0 1rem;color:#222}
h1{font-size:1.4rem;margin:0 0 1rem}h1 a{color:inherit;text-decoration:none}
form{display:flex;gap:.5rem;margin-bottom:1rem}input[name=q]{flex:1;font-size:1rem;padding:.45rem .6rem}
button{font-size:1rem;padding:.45rem 1rem}.meta{color:#666;font-size:.9rem;margin-bottom:1rem}
.hit{margin:1.2rem 0}.hit a.t{font-size:1.1rem}.url{color:#2a7a2a;font-size:.85rem;word-break:break-all}
.tags span{display:inline-block;background:#eef;border-radius:3px;padding:0 .35rem;margin-right:.3rem;font-size:.8rem}
mark{background:#ffe58a}.pager{display:flex;gap:1rem;margin:2rem 0}details{color:#555;font-size:.9rem}
code{background:#f4f4f4;padding:0 .2rem}
@media (prefers-color-scheme:dark){body{background:#151515;color:#ddd}.url{color:#7c7}.tags span{background:#334}mark{background:#665c00;color:#fff}code{background:#333}}
`;

function link(p, changes) {
  const q = new URLSearchParams(p);
  for (const [k, v] of Object.entries(changes)) {
    if (v === null) q.delete(k);
    else q.set(k, v);
  }
  return `?${q}`;
}

function page(e, p, env) {
  const title = env.SITE_TITLE || 'rusearch';
  const q = p.get('q') ?? '';
  const keep = new URLSearchParams();
  for (const k of ['q', 'boost', 'mode']) if (p.get(k)) keep.set(k, p.get(k));
  let body = '';
  if (q.trim()) {
    const n = 10;
    const offset = int(p.get('offset'), 0, 0, 10000);
    const r = JSON.parse(doSearch(e, new URLSearchParams({ ...Object.fromEntries(keep), n, offset })));
    body += `<div class="meta">共 ${r.total} 筆${r.relaxed ? '（沒有全部符合的，改列有任一個詞的）' : ''}，${r.took_ms} ms</div>`;
    for (const h of r.hits) {
      const u = safeUrl(h.url);
      const t = esc(h.title || h.url || h.id);
      body += `<div class="hit">${u ? `<a class="t" href="${esc(u)}">${t}</a>` : `<span class="t">${t}</span>`}
<div class="url">${esc(h.url || h.id)}</div><div>${mark(h.snippet)}</div>
${h.tags?.length ? `<div class="tags">${h.tags.map((x) => `<span>${esc(x)}</span>`).join('')}</div>` : ''}</div>`;
    }
    const prev = offset > 0 ? `<a href="${esc(link(keep, { offset: Math.max(0, offset - n) || null }))}">← 上一頁</a>` : '';
    const next = offset + r.count < r.total ? `<a href="${esc(link(keep, { offset: offset + n }))}">下一頁 →</a>` : '';
    if (prev || next) body += `<div class="pager">${prev}${next}</div>`;
  } else {
    const s = JSON.parse(call(e, e.stats()));
    body += `<div class="meta">索引裡有 ${s.docs} 份文件。</div>`;
  }
  const html = `<!doctype html><html lang="zh-Hant"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>${q ? `${esc(q)} - ` : ''}${esc(title)}</title>
<style>${CSS}</style></head><body><h1><a href="/">${esc(title)}</a></h1>
<form action="/" method="get"><input name="q" value="${esc(q)}" placeholder="搜尋…" autofocus>
${p.get('boost') ? `<input type="hidden" name="boost" value="${esc(p.get('boost'))}">` : ''}<button>搜尋</button></form>
${body}
<details><summary>查詢語法</summary><p><code>a b</code> 每個詞都要有、<code>a OR b</code>、<code>+a -b</code>、
<code>"片語"</code>、<code>title:詞</code>、<code>tag:標籤</code>、<code>site:github.com</code>、
<code>stars:&gt;=100</code>、<code>license:apache*</code>。網址加 <code>&amp;boost=stars</code> 依星數加權。
API：<code>/api/search</code>、<code>/api/doc</code>、<code>/api/stats</code>、<code>/api/export</code>。</p></details>
</body></html>`;
  return new Response(html, { headers: { 'content-type': 'text/html; charset=utf-8' } });
}

export default {
  async fetch(request, env) {
    try {
      const res = await handle(request, env);
      return request.method === 'HEAD' ? new Response(null, res) : res;
    } catch (err) {
      const status = err instanceof HttpError ? err.status : 500;
      if (status === 500) console.error(err);
      return new Response(JSON.stringify({ error: String(err.message || err) }), {
        status,
        headers: { 'content-type': 'application/json; charset=utf-8', ...API_HEADERS },
      });
    }
  },
};
