// 用 Node 測 rusearch-wasm：載入索引包，跑幾個查詢，印出時間。
// 用法：node scripts/wasm-smoke.mjs rusearch_wasm.wasm 索引.pack 查詢…
import fs from "node:fs";

const [wasmPath, packPath, ...queries] = process.argv.slice(2);
const t0 = performance.now();
const { instance } = await WebAssembly.instantiate(fs.readFileSync(wasmPath), {});
const e = instance.exports;
const enc = new TextEncoder(), dec = new TextDecoder();
const ERR = 0x80000000;

function put(bytes) {
  const p = e.alloc(bytes.length);
  new Uint8Array(e.memory.buffer, p, bytes.length).set(bytes);
  return [p, bytes.length];
}
function out(r) {
  const s = dec.decode(new Uint8Array(e.memory.buffer, e.out_ptr(), e.out_len()));
  if (r & ERR) throw new Error(JSON.parse(s).error);
  return s ? JSON.parse(s) : null;
}

const t1 = performance.now();
out(e.load(...put(fs.readFileSync(packPath))));
const t2 = performance.now();
console.log(`instantiate ${(t1 - t0).toFixed(1)} ms, load ${(t2 - t1).toFixed(1)} ms, memory ${(e.memory.buffer.byteLength / 2 ** 20).toFixed(0)} MB`);
console.log("stats", JSON.stringify(out(e.stats())));
for (const q of queries) {
  const a = performance.now();
  const r = out(e.search(...put(enc.encode(JSON.stringify({ q, n: 3 })))));
  const b = performance.now();
  console.log(`${q}\t${r.total}\t${r.hits.map((h) => h.id).join(",")}\t${(b - a).toFixed(2)} ms`);
}
if (queries.length) {
  const r = out(e.search(...put(enc.encode(JSON.stringify({ q: queries[0], n: 1 })))));
  const id = r.hits[0]?.id;
  if (id) console.log("doc", id, out(e.doc(...put(enc.encode(id)))).title);
}
try { out(e.search(...put(enc.encode("{bad")))); } catch (err) { console.log("error ok:", err.message.slice(0, 40)); }
