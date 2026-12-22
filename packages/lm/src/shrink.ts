/**
 * lm.tsv → 剪枝後的退回式模型 lm.bo.bin（見 backoff.ts）。runtime 預設優先載入它。
 * 用法：npx tsx packages/lm/src/shrink.ts [保留筆數（百萬，預設 12）] [lm.tsv] [lm.bo.bin]
 * LM_SHRINK_WEIGHTS=詞二:詞三:字二:字三（預設 1:1:2:2）；LM_SHRINK_BITS=8|16（量化前的機率位元，預設 8）。
 * 從 lm.tsv 建時預設寫第 3 版（binary fuse，hashtable.ts FuseTable）；LM_FORMAT=2 寫第 2 版（PackedTable）。
 * LM_PACK=指紋:機率:退回:一元 位元（第 3 版預設 10/14/8/9:4:3:8、第 2 版 10/14/8/8:4:3:8，docs/MEMORY.md §12、§13）：指紋只套二、三元表，
 * 可給一個數或「詞二/詞三/字二/字三」四個數；16:8:8:16 = 不減位元（LM_SHRINK_BITS=8 且 LM_FORMAT=2 時）。
 * 第 3 版每筆紀錄最多 32 位元：一元表固定 16 位元指紋＋兩欄，所以一元 ≤ 8；建表前就檢查。
 * 要 NODE_OPTIONS=--max-old-space-size=12000。
 * 第二個參數是 .bin（第 1 或 2 版的 lm.bo.bin）時不重建，只照 LM_PACK 重新打包成第 2 版（約 15 秒），忽略保留筆數；
 * 第 3 版的表不存完整雜湊，不能重新打包。
 */
import { LanguageModel } from './model.js';
import { BackoffLM, buildBackoff, scoreNgrams, selectTop } from './backoff.js';

const [keepM = '12', src = 'data/models/lm.tsv', dst = 'data/models/lm.bo.bin'] =
  process.argv.slice(2);
const weights = (process.env['LM_SHRINK_WEIGHTS'] ?? '1:1:2:2').split(':').map(Number);
const fuse = !src.endsWith('.bin') && process.env['LM_FORMAT'] !== '2';
const pack = process.env['LM_PACK'] ?? (fuse ? '10/14/8/9:4:3:8' : '10/14/8/8:4:3:8');
if (!/^\d+(\/\d+){0,3}:\d+:\d+:\d+$/.test(pack) || /^(\d+\/){1,2}\d+:/.test(pack))
  throw new Error(`LM_PACK=${pack}：要像 12:4:3:8 或 10/14/8/8:4:3:8`);
const [fps, prob, backoff, uni] = pack.split(':');
const f = fps!.split('/').map(Number);
const fp = f.length === 4 ? (f as [number, number, number, number]) : f[0]!;
if (fuse) {
  // 同 pack()：欄位元數不超過來源（機率、退回 LM_SHRINK_BITS，一元 16）；指紋依序詞二／詞三／字二／字三
  const q = (n: number) => Math.min(n, Number(process.env['LM_SHRINK_BITS'] ?? 8));
  const fpOf = (i: number) => (typeof fp === 'number' ? fp : fp[i]!);
  const bi = [0, 2].map((i) => fpOf(i) + q(Number(prob)) + q(Number(backoff)));
  const tri = [1, 3].map((i) => fpOf(i) + q(Number(prob)));
  if (Math.max(16 + 2 * Math.min(Number(uni), 16), ...bi, ...tri) > 32)
    throw new Error(`LM_PACK=${pack}：第 3 版每筆最多 32 位元（一元 ≤ 8），或用 LM_FORMAT=2`);
}
const t0 = Date.now();
let bo: BackoffLM;
let theta = NaN;
if (src.endsWith('.bin')) bo = await BackoffLM.load(src);
else {
  const full = await LanguageModel.load(src, { minBi: 1, minTri: 1 });
  const top = selectTop(await scoreNgrams(full, src), Number(keepM) * 1e6, weights);
  theta = top.theta;
  bo = await buildBackoff(full, src, top.scores, {
    theta,
    bits: Number(process.env['LM_SHRINK_BITS'] ?? 8) as 8 | 16,
  });
}
bo = bo.pack({ fp, prob: Number(prob), backoff: Number(backoff), uni: Number(uni), fuse });
await bo.save(dst);
console.log(
  `寫出 ${dst}（第 ${fuse ? 3 : 2} 版）：${src.endsWith('.bin') ? '重新打包' : `θ=${theta.toExponential(2)}`}（${pack}），` +
    `大表 ${(bo.bytes / 2 ** 20).toFixed(1)}MB，` +
    `筆數 ${bo.sizes.join('/')}，${((Date.now() - t0) / 1000).toFixed(0)}s`,
);
