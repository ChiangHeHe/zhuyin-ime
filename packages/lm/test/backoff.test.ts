import { describe, it, expect } from 'vitest';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { LanguageModel } from '../src/model.js';
import { BackoffLM, buildBackoff, scoreNgrams } from '../src/backoff.js';
import { FuseTable, HashTable, PackedTable, floatBits, logCodebook } from '../src/hashtable.js';

const TSV = [
  '#meta\t{}',
  'wu\t5\ta',
  'wu\t3\tb',
  'wu\t2\tc',
  'wu\t1\td',
  'wb\t2\ta b',
  'wb\t1\ta c',
  'wb\t2\tb a',
  'wb\t1\tc a',
  'wb\t1\ta d',
  // 句尾符只當過後接詞（不在一元計數裡，也不當上下文）
  'wb\t2\td \u0003',
  'wb\t1\tc \u0003',
  'wt\t2\tb a\tb',
  'wt\t1\ta b\ta',
  'wt\t1\tb a\tc',
  'cu\t4\tx',
  'cu\t2\ty',
  'cb\t2\tx y',
  'cb\t1\ty x',
  'ct\t1\tx y\tx',
].join('\n');

const WORDS = ['a', 'b', 'c', 'd', 'zz', ''];
const CTX = ['', 'a', 'b', 'c', 'd', 'zz'];

async function fixture(): Promise<{ tsv: string; full: LanguageModel; dir: string }> {
  const dir = mkdtempSync(path.join(tmpdir(), 'bo-'));
  const tsv = path.join(dir, 'lm.tsv');
  writeFileSync(tsv, TSV);
  return { tsv, full: await LanguageModel.load(tsv, { minBi: 1, minTri: 1 }), dir };
}

describe('logCodebook', () => {
  it('機率欄接近 0 的值不會量化成 0（0 代表沒存）；有 0 的欄保留精確的 0', () => {
    const col = (vals: number[]) => Uint32Array.from(vals, floatBits);
    const prob = logCodebook(col([-20, -0.003, -0.0001, -5]), 8);
    for (const v of [-0.003, -0.0001]) expect(prob.lut[prob.encode(floatBits(v))]).toBeLessThan(0);
    const alpha = logCodebook(col([0, -3, -0.02]), 8);
    expect(alpha.lut[alpha.encode(floatBits(0))]).toBe(0);
  });
});

describe('BackoffLM', () => {
  it('不剪枝（θ=0）時與 KN 計數模型相同，存讀檔後也相同', async () => {
    const { tsv, full, dir } = await fixture();
    const scores = await scoreNgrams(full, tsv);
    const bo = await buildBackoff(full, tsv, scores, { theta: 0, bits: 16 });
    const file = path.join(dir, 'lm.bo.bin');
    await bo.save(file);
    const re = await BackoffLM.load(file);
    for (const m of [bo, re])
      for (const w of WORDS)
        for (const c1 of CTX)
          for (const c2 of CTX) {
            // 只差 16 位元均勻量化（每格約 1e-4）
            expect(m.wordLogProb(w, c1, c2)).toBeCloseTo(full.wordLogProb(w, c1, c2), 3);
          }
    expect(re.charSequenceLogProb('xyx', ['', ''])).toBeCloseTo(
      full.charSequenceLogProb('xyx', ['', '']),
      3,
    );
  });

  it('剪枝後每個上下文的機率總和仍為 1', async () => {
    const { tsv, full } = await fixture();
    const scores = await scoreNgrams(full, tsv);
    const bo = await buildBackoff(full, tsv, scores, { theta: 0.05, bits: 16 });
    expect(bo.sizes[1]! + bo.sizes[2]!).toBeLessThan(8);
    // 詞彙內的詞總和 = 1 − 詞彙外的質量（未剪枝模型同一上下文的總和當基準）
    for (const [c1, c2] of [
      ['b', 'a'],
      ['', 'a'],
      ['zz', 'b'],
    ] as const) {
      const sum = (m: { wordLogProb: (w: string, a: string, b: string) => number }) =>
        ['a', 'b', 'c', 'd'].reduce((s, w) => s + Math.exp(m.wordLogProb(w, c1, c2)), 0);
      expect(sum(bo)).toBeCloseTo(sum(full), 2);
    }
  });

  it('緊密格式：不減位元與原表逐位元相同；減位元後有存的不會變成沒存；轉兩次與轉一次相同；存讀檔不變', async () => {
    const { tsv, full, dir } = await fixture();
    const scores = await scoreNgrams(full, tsv);
    const bo = await buildBackoff(full, tsv, scores, { theta: 0, bits: 8 });
    const lossy = { fp: 12, prob: 2, backoff: 1, uni: 4 };
    const exact = bo.pack();
    const small = bo.pack(lossy);
    const twice = exact.pack(lossy);
    const file = path.join(dir, 'lm.bo.bin');
    await small.save(file);
    const re = await BackoffLM.load(file);
    expect(small.bytes).toBeLessThan(exact.bytes);
    for (const w of WORDS)
      for (const c1 of CTX)
        for (const c2 of CTX) {
          const p = small.wordLogProb(w, c1, c2);
          expect(exact.wordLogProb(w, c1, c2)).toBe(bo.wordLogProb(w, c1, c2));
          expect(twice.wordLogProb(w, c1, c2)).toBe(p);
          expect(re.wordLogProb(w, c1, c2)).toBe(p);
          expect(p).toBeLessThan(0);
          for (const [x, y] of [[c2, w]] as const)
            if (bo.word.bi.get2(x, y, 0)) expect(small.word.bi.get2(x, y, 0)).toBeLessThan(0);
        }
    expect(re.charSequenceLogProb('xyx', ['', ''])).toBe(
      small.charSequenceLogProb('xyx', ['', '']),
    );
  });

  it('第 3 版（binary fuse）：有存的鍵查到的值與第 2 版相同；存讀檔不變；.bin 來源不能轉', async () => {
    const { tsv, full, dir } = await fixture();
    const scores = await scoreNgrams(full, tsv);
    const bo = await buildBackoff(full, tsv, scores, { theta: 0, bits: 8 });
    const lossy = { fp: 12, prob: 2, backoff: 1, uni: 4 };
    const v2 = bo.pack(lossy);
    const v3 = bo.pack({ ...lossy, fuse: true });
    const file = path.join(dir, 'lm.bo.bin');
    await v3.save(file);
    const re = await BackoffLM.load(file);
    expect(re.word.tri).toBeInstanceOf(FuseTable);
    for (const w of WORDS) {
      if (bo.word.uni.get(w, 0))
        for (const c of [0, 1]) expect(v3.word.uni.get(w, c)).toBe(v2.word.uni.get(w, c));
      for (const c1 of CTX) {
        if (bo.word.bi.get2(c1, w, 0))
          for (const c of [0, 1]) expect(v3.word.bi.get2(c1, w, c)).toBe(v2.word.bi.get2(c1, w, c));
        for (const c2 of CTX) {
          if (bo.word.tri.get3(c1, c2, w))
            expect(v3.word.tri.get3(c1, c2, w)).toBe(v2.word.tri.get3(c1, c2, w));
          expect(re.wordLogProb(w, c1, c2)).toBe(v3.wordLogProb(w, c1, c2));
        }
      }
    }
    expect(() => re.pack({ fuse: true })).toThrow();
    expect(() => v2.pack({ fuse: true })).toThrow();
  });
});

describe('FuseTable', () => {
  it('兩萬筆：每筆查到的值與 PackedTable 相同、比它小；沒存的鍵誤中率約 1/2^指紋位元', () => {
    const h = new HashTable(2);
    const n = 20000;
    for (let i = 0; i < n; i++) {
      h.add(`k${i}`, 0, floatBits(-1 - (i % 97) / 10));
      if (i % 3) h.add(`k${i}`, 1, floatBits(-(i % 13) / 4));
    }
    const t = h.toPerfectFloat(8);
    const p = PackedTable.from(t, 10, [4, 3]);
    const f = FuseTable.from(p, t.keys!);
    expect(f.segLen).toBeGreaterThan(1);
    expect(f.bytes).toBeLessThan(p.bytes);
    for (let i = 0; i < n; i++)
      for (const c of [0, 1]) expect(f.get(`k${i}`, c)).toBe(p.get(`k${i}`, c));
    let hits = 0;
    for (let i = 0; i < n; i++) if (f.get(`x${i}`, 0)) hits++;
    expect(hits).toBeLessThan((3 * n) / 1024);
  });
});
