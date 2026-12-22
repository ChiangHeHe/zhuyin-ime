/**
 * 開放定址雜湊表：key 只存兩組 32-bit 雜湊（不存字串），值為 Uint32 欄位。
 *
 * 為什麼不用 Map：數千萬筆 n-gram 存成 JS 物件時，每次 major GC 都要走過整個 heap
 * （實測每句約 700ms，L6 重排的大張量會頻繁觸發）。typed array 內容 GC 不掃描。
 * 64-bit 指紋在 5000 萬筆內的任意碰撞機率約 1e-4，對機率估計無實質影響。
 */
let h1 = 0;
let h2 = 0;

function fmix(h: number): number {
  h ^= h >>> 16;
  h = Math.imul(h, 0x85ebca6b);
  h ^= h >>> 13;
  h = Math.imul(h, 0xc2b2ae35);
  return (h ^ (h >>> 16)) >>> 0;
}

// 逐字元累加的雜湊狀態：分段餵入（feed／feedCode）與一次餵整個字串的結果相同，
// 所以查 "c2 w" 時不必先組出字串（解碼時每鍵上萬次查詢，組字串是主要垃圾來源之一）。
let fa = 0;
let fb = 0;
let flen = 0;

function feed(s: string): void {
  let a = fa;
  let b = fb;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    a = Math.imul(a ^ c, 0x01000193);
    b = (Math.imul(b, 31) + c) | 0;
  }
  fa = a;
  fb = b;
  flen += s.length;
}

function feedCode(c: number): void {
  fa = Math.imul(fa ^ c, 0x01000193);
  fb = (Math.imul(fb, 31) + c) | 0;
  flen++;
}

/** 收尾：算出兩組雜湊到模組變數 h1/h2（避免每次查詢配置 tuple）。 */
function finish(): void {
  h1 = fmix(fa);
  h2 = fmix(fb ^ flen);
  // k1=0 保留給空槽
  if (h1 === 0) h1 = 1;
}

function hashKey(key: string): void {
  fa = 0x811c9dc5;
  fb = 0;
  flen = 0;
  feed(key);
  finish();
}

/** 等同 hashKey(`${x} ${y}`)（二元鍵、三元上下文） */
function hash2(x: string, y: string): void {
  hash2Raw(x, y);
  finish();
}

/** 等同 hashKey(`${x} ${y}\t${z}`)（三元鍵） */
function hash3(x: string, y: string, z: string): void {
  hash2Raw(x, y);
  feedCode(9);
  feed(z);
  finish();
}

/** 餵入 `${x} ${y}`，不收尾 */
function hash2Raw(x: string, y: string): void {
  fa = 0x811c9dc5;
  fb = 0;
  flen = 0;
  feed(x);
  feedCode(32);
  feed(y);
}

/**
 * 計數的對數量化碼本：小於 exact 的值原樣存，以上按等比級距編碼到 2^bits 個碼，
 * 上限 2^32。16 位元：exact=4096，相對誤差約 1e-4；8 位元：exact=16，約 4%。
 */
export interface Codebook {
  encode: (v: number) => number;
  lut: Float64Array;
}

function codebook(bits: QuantBits): Codebook {
  const n = 1 << bits;
  const exact = { 16: 4096, 8: 16, 6: 8, 4: 4 }[bits];
  const logR = Math.log(2 ** 32 / exact) / (n - 1 - exact);
  const lut = new Float64Array(n);
  for (let c = 0; c < n; c++) lut[c] = c < exact ? c : exact * Math.exp((c - exact) * logR);
  const encode = (v: number): number =>
    v < exact ? v : Math.min(n - 1, exact + Math.round(Math.log(v / exact) / logR));
  return { encode, lut };
}

const f32 = new Float32Array(1);
const u32 = new Uint32Array(f32.buffer);

/** Float32 的位元樣式（HashTable 的 Uint32 欄位暫存浮點值用） */
export function floatBits(v: number): number {
  f32[0] = v;
  return u32[0]!;
}

/**
 * 對數機率／退回權重的均勻碼本：[最小值, 最大值]（含 0）等距切成 2^bits 格，最接近 0 的那格改成精確的 0。
 * 不用分位數切：分位數把格子花在筆數多的中段，高機率的尾端（log p 接近 0）一格很寬，
 * 實測 8 位元時口語句準掉約 11 點；均勻切每格誤差上限是範圍 / 2^(bits+1)。
 * encode 吃 Float32 位元樣式（見 floatBits），回傳最近代表值的碼。
 */
export function logCodebook(bits: Uint32Array, nbits: 8 | 16): Codebook {
  const vals = new Float32Array(bits.buffer, bits.byteOffset, bits.length);
  let min = Infinity;
  let max = -Infinity;
  let hasZero = false;
  for (const v of vals) {
    if (v < min) min = v;
    if (v > max) max = v;
    if (v === 0) hasZero = true;
  }
  if (!vals.length) min = max = 0;
  const n = 1 << nbits;
  const step = (max - min) / (n - 1) || 1;
  const centers = Array.from({ length: n }, (_, c) => min + c * step);
  // 0 在查表時代表「沒存」：只有真的含 0 的欄（退回權重沒設）才放精確的 0。
  // 機率欄全是負的，接近 0 的（P≈1）必須留在最大的負值，否則會被當成沒存而退回
  if (hasZero) centers[Math.round(-min / step)] = 0;
  const lut = Float64Array.from(new Set(centers)).sort();
  const zero = lut.indexOf(0);
  const encode = (b: number): number => {
    u32[0] = b;
    const v = f32[0]!;
    if (v === 0) return zero;
    let lo = 0;
    let hi = lut.length - 1;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (v > (lut[mid]! + lut[mid + 1]!) / 2) lo = mid + 1;
      else hi = mid;
    }
    return lo;
  };
  return { encode, lut };
}

/** 計數量化位元數；4／6 仍存在 Uint8（只省碼本精度，不省空間，用來量準確率） */
export type QuantBits = 4 | 6 | 8 | 16;
/** 凍結後的指紋位元數：k1 32 bit，加 k2 的 0／8／16 bit */
export type Fingerprint = 32 | 40 | 48;

export class HashTable implements CountTable {
  private k1: Uint32Array;
  /** 凍結後只留 h2 低 16／8 位元（48／40-bit 指紋）；長度 0 = 只用 k1（32-bit 指紋） */
  private k2: Uint32Array | Uint16Array | Uint8Array;
  /** h2 與 k2 比較前的遮罩（依 k2 寬度） */
  private k2mask = 0xffffffff;
  private cols: Array<Uint32Array | Uint16Array | Uint8Array>;
  private cap: number;
  /** 凍結（量化）後的解碼表；null = 原始 Uint32 計數 */
  private lut: Float64Array | null = null;
  size = 0;

  constructor(
    readonly ncols: number,
    capacity = 1 << 16,
  ) {
    this.k1 = new Uint32Array(capacity);
    this.k2 = new Uint32Array(capacity);
    this.cols = Array.from({ length: ncols }, () => new Uint32Array(capacity));
    this.cap = capacity;
  }

  /** 找到 h1/h2 的槽位；不存在時回傳 ~空槽位（負數）。 */
  private slot(): number {
    const b2 = (h2 & this.k2mask) >>> 0;
    let i = h1 % this.cap;
    for (;;) {
      const a = this.k1[i]!;
      if (a === h1 && (this.k2.length === 0 || this.k2[i] === b2)) return i;
      if (a === 0) return ~i;
      if (++i === this.cap) i = 0;
    }
  }

  get(key: string, col = 0): number {
    hashKey(key);
    return this.found(col);
  }

  /** 等同 get(`${x} ${y}`)，不組字串 */
  get2(x: string, y: string, col = 0): number {
    hash2(x, y);
    return this.found(col);
  }

  /** 等同 get(`${x} ${y}\t${z}`)，不組字串 */
  get3(x: string, y: string, z: string, col = 0): number {
    hash3(x, y, z);
    return this.found(col);
  }

  private found(col: number): number {
    const i = this.slot();
    if (i < 0) return 0;
    const v = this.cols[col]![i]!;
    return this.lut ? this.lut[v]! : v;
  }

  has(key: string): boolean {
    hashKey(key);
    return this.slot() >= 0;
  }

  /** cols[col][key] += v；key 不存在則先插入（其他欄為 0）。 */
  add(key: string, col: number, v: number): void {
    if (this.lut) throw new Error('HashTable 已凍結');
    if (this.size + 1 > this.cap * 0.6) this.rehash(this.cap * 2);
    hashKey(key);
    let i = this.slot();
    if (i < 0) {
      i = ~i;
      this.k1[i] = h1;
      this.k2[i] = h2;
      this.size++;
    }
    this.cols[col]![i]! += v;
  }

  /**
   * 量化並壓緊：計數改存 bits 位元碼、指紋縮成 48 bit、容量收到 size/load。
   * 之後唯讀。48-bit 指紋在 4000 萬筆內約有個位數碰撞，碰撞者保留先到的一筆。
   */
  freeze(bits: QuantBits, load = 0.75, fp: Fingerprint = 48): void {
    const q = codebook(bits);
    this.rehash(Math.ceil(this.size / load), bits, q.encode, fp);
    this.lut = q.lut;
  }

  private rehash(
    cap: number,
    bits?: QuantBits,
    encode?: (v: number) => number,
    fp: Fingerprint = 48,
  ): void {
    const { k1, k2, cols } = this;
    const Col = bits === 16 ? Uint16Array : bits ? Uint8Array : Uint32Array;
    this.k1 = new Uint32Array(cap);
    this.k2 = !bits
      ? new Uint32Array(cap)
      : fp === 40
        ? new Uint8Array(cap)
        : new Uint16Array(fp === 48 ? cap : 0);
    this.k2mask = 2 ** (8 * this.k2.BYTES_PER_ELEMENT) - 1;
    this.cols = Array.from({ length: this.ncols }, () => new Col(cap));
    this.cap = cap;
    for (let j = 0; j < k1.length; j++) {
      if (k1[j] === 0) continue;
      h1 = k1[j]!;
      h2 = k2[j]!;
      let i = this.slot();
      if (i >= 0) {
        this.size--;
        continue;
      }
      i = ~i;
      this.k1[i] = h1;
      if (this.k2.length) this.k2[i] = h2;
      for (let c = 0; c < this.ncols; c++)
        this.cols[c]![i] = encode ? encode(cols[c]![j]!) : cols[c]![j]!;
    }
  }

  /** 序列化用（lm.bin）：內部陣列與量化位元數（0 = 未量化）。 */
  dump(): { bits: 0 | QuantBits; size: number; arrays: ArrayBufferView[] } {
    const bits = this.lut ? (Math.log2(this.lut.length) as QuantBits) : 0;
    return { bits, size: this.size, arrays: [this.k1, this.k2, ...this.cols] };
  }

  /** dump() 的反向：arrays 直接當成表的儲存（不複製），型別須與 bits 對應。 */
  static restore(
    ncols: number,
    bits: 0 | QuantBits,
    size: number,
    arrays: ArrayBufferView[],
  ): HashTable {
    const t = new HashTable(ncols, 0);
    t.k1 = arrays[0] as Uint32Array;
    t.k2 = arrays[1] as Uint32Array | Uint16Array | Uint8Array;
    t.k2mask = 2 ** (8 * t.k2.BYTES_PER_ELEMENT) - 1;
    t.cols = arrays.slice(2) as Array<Uint32Array | Uint16Array | Uint8Array>;
    t.cap = t.k1.length;
    t.size = size;
    if (bits) t.lut = codebook(bits).lut;
    return t;
  }

  /** 佔用位元組數（鍵＋值陣列） */
  get bytes(): number {
    return [this.k1, this.k2, ...this.cols].reduce((s, a) => s + a.byteLength, 0);
  }

  /** 以未凍結表（完整 64-bit 雜湊）建最小完美雜湊表，值量化成 bits 位元。 */
  toPerfect(bits: 8 | 16): PerfectTable {
    if (this.lut) throw new Error('toPerfect 需要未凍結的表');
    return PerfectTable.build(this.k1, this.k2 as Uint32Array, this.cols as Uint32Array[], bits);
  }

  /** 欄位存 Float32 位元樣式（floatBits）時：每欄各建均勻碼本（logCodebook），再建 PerfectTable。 */
  toPerfectFloat(bits: 8 | 16, fpBits: 16 | 32 = 16): PerfectTable {
    if (this.lut) throw new Error('toPerfectFloat 需要未凍結的表');
    const cols = this.cols as Uint32Array[];
    const used = cols.map((c) => c.filter((_, i) => this.k1[i] !== 0));
    const books = used.map((c) => logCodebook(c, bits));
    return PerfectTable.build(this.k1, this.k2 as Uint32Array, cols, bits, books, fpBits);
  }
}

/** 只讀查詢介面：HashTable（載入中／一般）與 PerfectTable（打包後）共用。 */
export interface CountTable {
  readonly ncols: number;
  readonly size: number;
  readonly bytes: number;
  get(key: string, col?: number): number;
  get2(x: string, y: string, col?: number): number;
  get3(x: string, y: string, z: string, col?: number): number;
}

/** 平均每桶鍵數；位移值 16 bit，所以每鍵約 4 bit */
const BUCKET_LOAD = 4;
/** 槽數 = 鍵數 / SLOT_LOAD：留 3% 空槽，最後幾個桶才找得到位置 */
const SLOT_LOAD = 0.97;

const pick = (h: number, n: number): number => Math.floor((h * n) / 4294967296);

/**
 * 最小完美雜湊表（hash-and-displace，PTHash 類）：每個桶存一個 16-bit 位移值，
 * 鍵 → 桶 → 位移值 → 唯一的槽；不存鍵，只存 16-bit 指紋（h2 高 16 位，0 = 空槽）。
 * 查詢固定 2–3 次陣列讀取、沒有探測。代價：查不存在的鍵約 1/65536 誤中（HashTable fp=40 約 1/2^40）。
 * 只能整批建（打包時），之後唯讀。
 */
export class PerfectTable implements CountTable {
  private constructor(
    readonly ncols: number,
    readonly size: number,
    readonly bits: 8 | 16,
    readonly seed: number,
    private readonly pilots: Uint16Array,
    /** 指紋：Uint16（h2 高 16 位）或 Uint32（整個 h2）；0 = 空槽 */
    private readonly fp: Uint16Array | Uint32Array,
    private readonly cols: Array<Uint8Array | Uint16Array>,
    /** 每欄的碼本解碼表（計數表各欄相同；機率表各欄不同） */
    readonly luts: Float64Array[],
    /** 每槽的完整雜湊（只有剛 build 的表有，不存檔）：建第 3 版（FuseTable）用 */
    readonly keys?: SlotKeys,
  ) {}

  static bucket(seed: number, nb: number): number {
    return pick(fmix((h2 ^ seed) >>> 0), nb);
  }

  static slot(pilot: number, seed: number, ns: number): number {
    return pick(fmix((h1 ^ Math.imul(pilot + 1, 0x9e3779b1) ^ seed) >>> 0), ns);
  }

  private static tag(wide: boolean): number {
    return (wide ? h2 : h2 >>> 16) || 1;
  }

  get(key: string, col = 0): number {
    hashKey(key);
    return this.found(col);
  }

  get2(x: string, y: string, col = 0): number {
    hash2(x, y);
    return this.found(col);
  }

  get3(x: string, y: string, z: string, col = 0): number {
    hash3(x, y, z);
    return this.found(col);
  }

  private found(col: number): number {
    const b = PerfectTable.bucket(this.seed, this.pilots.length);
    const s = PerfectTable.slot(this.pilots[b]!, this.seed, this.fp.length);
    return this.fp[s] === PerfectTable.tag(this.fp.BYTES_PER_ELEMENT === 4)
      ? this.luts[col]![this.cols[col]![s]!]!
      : 0;
  }

  get bytes(): number {
    return [this.pilots, this.fp, ...this.cols].reduce((s, a) => s + a.byteLength, 0);
  }

  static build(
    k1: Uint32Array,
    k2: Uint32Array,
    cols: Uint32Array[],
    bits: 8 | 16,
    books: Codebook[] = cols.map(() => codebook(bits)),
    fpBits: 16 | 32 = 16,
  ): PerfectTable {
    const items: number[] = [];
    for (let j = 0; j < k1.length; j++) if (k1[j] !== 0) items.push(j);
    const n = items.length;
    const nb = Math.max(1, Math.ceil(n / BUCKET_LOAD));
    const ns = Math.max(1, Math.ceil(n / SLOT_LOAD));
    for (let seed = 0x5bd1e995; ; seed = fmix(seed + 1)) {
      // 依桶分組（CSR），大桶先放
      const bucketOf = new Uint32Array(n);
      const count = new Uint32Array(nb + 1);
      for (let i = 0; i < n; i++) {
        h2 = k2[items[i]!]!;
        bucketOf[i] = PerfectTable.bucket(seed, nb);
        count[bucketOf[i]! + 1]!++;
      }
      for (let b = 0; b < nb; b++) count[b + 1]! += count[b]!;
      const member = new Uint32Array(n);
      const fill = count.slice(0, nb);
      for (let i = 0; i < n; i++) member[fill[bucketOf[i]!]!++] = i;
      const order = Array.from({ length: nb }, (_, b) => b).sort(
        (x, y) => count[y + 1]! - count[y]! - (count[x + 1]! - count[x]!),
      );
      const taken = new Uint8Array(ns);
      const pilots = new Uint16Array(nb);
      const slotOf = new Uint32Array(n);
      const tmp: number[] = [];
      let ok = true;
      for (const b of order) {
        const lo = count[b]!;
        const hi = count[b + 1]!;
        if (lo === hi) continue;
        let p = 0;
        for (; p < 65536; p++) {
          tmp.length = 0;
          for (let m = lo; m < hi; m++) {
            h1 = k1[items[member[m]!]!]!;
            const s = PerfectTable.slot(p, seed, ns);
            if (taken[s] || tmp.includes(s)) break;
            tmp.push(s);
          }
          if (tmp.length === hi - lo) break;
        }
        if (p === 65536) {
          ok = false; // 同桶兩鍵 h1 相同等極少見情況：換 seed 重來
          break;
        }
        pilots[b] = p;
        for (let m = lo; m < hi; m++) {
          taken[tmp[m - lo]!] = 1;
          slotOf[member[m]!] = tmp[m - lo]!;
        }
      }
      if (!ok) continue;
      const fp = fpBits === 32 ? new Uint32Array(ns) : new Uint16Array(ns);
      const Col = bits === 16 ? Uint16Array : Uint8Array;
      const out = cols.map(() => new Col(ns));
      const keys = { k1: new Uint32Array(ns), k2: new Uint32Array(ns) };
      for (let i = 0; i < n; i++) {
        const j = items[i]!;
        const s = slotOf[i]!;
        h2 = k2[j]!;
        fp[s] = PerfectTable.tag(fpBits === 32);
        keys.k1[s] = k1[j]!;
        keys.k2[s] = h2;
        for (let c = 0; c < cols.length; c++) out[c]![s] = books[c]!.encode(cols[c]![j]!);
      }
      return new PerfectTable(
        cols.length,
        n,
        bits,
        seed,
        pilots,
        fp,
        out,
        books.map((q) => q.lut),
        keys,
      );
    }
  }

  /** 序列化用（lm.bin）。 */
  dump(): { bits: 8 | 16; seed: number; size: number; arrays: ArrayBufferView[] } {
    return {
      bits: this.bits,
      seed: this.seed,
      size: this.size,
      arrays: [this.pilots, this.fp, ...this.cols],
    };
  }

  /** dump() 的反向：arrays 直接當成表的儲存（不複製）。 */
  static restore(
    ncols: number,
    bits: 8 | 16,
    seed: number,
    size: number,
    arrays: ArrayBufferView[],
    luts?: Float64Array[],
  ): PerfectTable {
    const [pilots, fp, ...cols] = arrays;
    return new PerfectTable(
      ncols,
      size,
      bits,
      seed,
      pilots as Uint16Array,
      fp as Uint16Array | Uint32Array,
      cols as Array<Uint8Array | Uint16Array>,
      luts ?? cols.map(() => codebook(bits).lut),
    );
  }
}

/** 讀 a 從第 pos 位元起的 n 位元（n ≤ 32，低位元在前） */
export function getBits(a: Uint8Array, pos: number, n: number): number {
  const i = Math.floor(pos / 8);
  const sh = pos % 8;
  let v = 0;
  for (let k = 0, mul = 1; k * 8 < sh + n; k++, mul *= 256) v += a[i + k]! * mul;
  return Math.floor(v / 2 ** sh) % 2 ** n;
}

function setBits(a: Uint8Array, pos: number, n: number, v: number): void {
  for (let j = 0; j < n; j++, v = Math.floor(v / 2))
    if (v % 2) a[Math.floor((pos + j) / 8)]! |= 1 << ((pos + j) % 8);
}

/** n 筆 bits 位元的緊密陣列；尾端多留 8 個 0 位元組，讀的一方可以一次讀 8 位元組不越界 */
function packedBytes(n: number, bits: number): Uint8Array {
  return new Uint8Array(Math.ceil((n * bits) / 8) + 8);
}

/**
 * 碼重新量化成 2^q 格（lm.bo.bin 第 2 版）。vals：用到的碼的值（遞增），w：筆數。
 * uniform：均勻碼本（一元表；同 logCodebook）；否則依筆數加權的最佳一維 k-means（DP，二、三元表）。
 * 精確的 0（退回權重「沒存」）自成一格，機率欄的代表值是負值的加權平均，不會變成 0。
 * 與 native/src/lm.rs 曾有的模擬開關（2026-12-22，docs/MEMORY.md §12）逐位元相同。
 */
function requantize(vals: number[], w: number[], q: number, uniform: boolean): number[] {
  const k = 2 ** q;
  if (uniform) {
    let min = Infinity;
    let max = -Infinity;
    for (const v of vals) {
      min = Math.min(min, v);
      max = Math.max(max, v);
    }
    const step = max > min ? (max - min) / (k - 1) : 1;
    const centers = Array.from({ length: k }, (_, c) => min + c * step);
    if (vals.includes(0)) centers[Math.round(-min / step)] = 0;
    return vals.map((v) => {
      if (v === 0) return 0;
      let i = 0;
      while (i < k && centers[i]! < v) i++;
      if (i === 0) return centers[0]!;
      if (i === k) return centers[k - 1]!;
      return v - centers[i - 1]! <= centers[i]! - v ? centers[i - 1]! : centers[i]!;
    });
  }
  const nz = vals.flatMap((v, i) => (v !== 0 ? [i] : []));
  const g = nz.length < vals.length ? k - 1 : k;
  const out = vals.slice();
  const n = nz.length;
  if (n <= g) return out;
  // DP 是 O(g·n²)：來源是 8 位元碼（n ≤ 256）才算得動
  if (n > 4096) throw new Error(`k-means 碼本的來源有 ${n} 個值，太多（用 8 位元的來源打包）`);
  const pw = new Float64Array(n + 1);
  const px = new Float64Array(n + 1);
  const pxx = new Float64Array(n + 1);
  nz.forEach((i, j) => {
    pw[j + 1] = pw[j]! + w[i]!;
    px[j + 1] = px[j]! + w[i]! * vals[i]!;
    pxx[j + 1] = pxx[j]! + w[i]! * vals[i]! * vals[i]!;
  });
  const cost = (a: number, b: number): number => {
    const sx = px[b]! - px[a]!;
    return pxx[b]! - pxx[a]! - (sx * sx) / (pw[b]! - pw[a]!);
  };
  const d = Array.from({ length: g + 1 }, () => new Float64Array(n + 1).fill(Infinity));
  const from = Array.from({ length: g + 1 }, () => new Uint32Array(n + 1));
  d[0]![0] = 0;
  for (let c = 1; c <= g; c++)
    for (let b = c; b <= n; b++)
      for (let a = c - 1; a < b; a++) {
        const v = d[c - 1]![a]! + cost(a, b);
        if (v < d[c]![b]!) {
          d[c]![b] = v;
          from[c]![b] = a;
        }
      }
  for (let c = g, b = n; c >= 1; c--) {
    const a = from[c]![b]!;
    const mean = (px[b]! - px[a]!) / (pw[b]! - pw[a]!);
    for (const i of nz.slice(a, b)) out[i] = mean;
    b = a;
  }
  return out;
}

/** PackedTable.from 的來源：位移值、指紋、各欄的碼（未壓縮）與各自的位元數 */
interface Unpacked {
  seed: number;
  size: number;
  pilots: ArrayLike<number>;
  fp: ArrayLike<number>;
  srcFp: number;
  cols: Array<ArrayLike<number>>;
  srcBits: number[];
  luts: Float64Array[];
}

/**
 * 位元緊密版的最小完美雜湊表（lm.bo.bin 第 2 版）：鍵 → 槽的算法與 PerfectTable 相同，
 * 但位移值、指紋、各欄都只用需要的位元數，且每槽的指紋與各欄連在同一筆紀錄裡（一次查詢讀一處）。
 * 紀錄＝指紋（fpBits，h2 高位，0＝空槽）、欄 0、欄 1…，低位元在前。
 */
export class PackedTable implements CountTable {
  readonly recBits: number;

  constructor(
    readonly ncols: number,
    readonly size: number,
    readonly seed: number,
    readonly nb: number,
    readonly ns: number,
    readonly pilotBits: number,
    readonly pilots: Uint8Array,
    readonly fpBits: number,
    readonly colBits: number[],
    readonly recs: Uint8Array,
    readonly luts: Float64Array[],
  ) {
    this.recBits = colBits.reduce((s, b) => s + b, fpBits);
  }

  /**
   * 換成緊密版（來源是 PerfectTable 或另一個 PackedTable）：指紋留高 fpBits 位元，
   * 各欄重新量化成 colBits[c] 位元（不比來源多；沒給＝不減）。都不減時查詢結果與來源逐位元相同。
   * uniform：用均勻碼本（一元表），否則 k-means（見 requantize）。
   */
  static from(
    t: PerfectTable | PackedTable,
    fpBits?: number,
    colBits: Array<number | undefined> = [],
    uniform = false,
  ): PackedTable {
    const { seed, size, pilots, fp, srcFp, cols, srcBits, luts } =
      t instanceof PackedTable ? t.unpack() : PackedTable.unpackPerfect(t);
    fpBits ??= srcFp;
    const ok = (b: number | undefined, max: number): boolean =>
      b === undefined || (Number.isInteger(b) && b >= 1 && b <= max);
    if (!ok(fpBits, srcFp) || !colBits.every((b) => ok(b, 16)))
      throw new Error(
        `位元數不合：指紋 ${fpBits}（1..${srcFp}）、各欄 ${colBits.join(',')}（1..16）`,
      );
    const nb = pilots.length;
    const ns = fp.length;
    let maxP = 0;
    for (let b = 0; b < nb; b++) maxP = Math.max(maxP, pilots[b]!);
    const pilotBits = maxP ? 32 - Math.clz32(maxP) : 0;
    const P = packedBytes(nb, pilotBits);
    for (let b = 0; b < nb; b++) setBits(P, b * pilotBits, pilotBits, pilots[b]!);
    const qb = cols.map((_, c) => Math.min(colBits[c] ?? srcBits[c]!, srcBits[c]!));
    // 不減位元時沿用原碼與原碼本（未用到的碼也留著，與原表逐位元相同）
    const keep = qb.map((q, c) => q === srcBits[c]);
    const recBits = qb.reduce((s, b) => s + b, fpBits);
    if (recBits > 57) throw new Error(`每槽 ${recBits} 位元，超過讀取端的 57`);
    // 減位元的欄：舊碼 → 新碼、新碼本
    const books = cols.map((col, c) => {
      if (keep[c]) return { code: new Uint32Array(0), lut: luts[c]! };
      const lut = luts[c]!;
      const cnt = new Float64Array(lut.length);
      for (let s = 0; s < ns; s++) if (fp[s]) cnt[col[s]!]!++;
      const used = [...cnt.keys()].filter((i) => cnt[i]! > 0);
      const vals = used.map((i) => lut[i]!);
      const reps = requantize(
        vals,
        used.map((i) => cnt[i]!),
        qb[c]!,
        uniform,
      );
      const newLut = Float64Array.from(new Set(reps)).sort();
      const code = new Uint32Array(lut.length);
      used.forEach((i, j) => (code[i] = newLut.indexOf(reps[j]!)));
      return { code, lut: newLut };
    });
    const R = packedBytes(ns, recBits);
    for (let s = 0; s < ns; s++) {
      if (!fp[s]) continue;
      const pos = s * recBits;
      setBits(R, pos, fpBits, fp[s]! >>> (srcFp - fpBits) || 1);
      let off = fpBits;
      cols.forEach((col, c) => {
        setBits(R, pos + off, qb[c]!, keep[c] ? col[s]! : books[c]!.code[col[s]!]!);
        off += qb[c]!;
      });
    }
    const out = books.map((b) => b.lut);
    return new PackedTable(cols.length, size, seed, nb, ns, pilotBits, P, fpBits, qb, R, out);
  }

  private static unpackPerfect(t: PerfectTable): Unpacked {
    const { seed, size, bits, arrays } = t.dump();
    const [pilots, fp, ...cols] = arrays as Array<Uint8Array | Uint16Array | Uint32Array>;
    const srcFp = fp!.BYTES_PER_ELEMENT * 8;
    return {
      seed,
      size,
      pilots: pilots!,
      fp: fp!,
      srcFp,
      cols,
      srcBits: cols.map(() => bits),
      luts: t.luts,
    };
  }

  private unpack(): Unpacked {
    const R = this.recBits;
    const pilots = Uint32Array.from({ length: this.nb }, (_, b) =>
      getBits(this.pilots, b * this.pilotBits, this.pilotBits),
    );
    const fp = Uint32Array.from({ length: this.ns }, (_, s) =>
      getBits(this.recs, s * R, this.fpBits),
    );
    let off = this.fpBits;
    const cols = this.colBits.map((n) => {
      const at = off;
      off += n;
      return Uint32Array.from({ length: this.ns }, (_, s) => getBits(this.recs, s * R + at, n));
    });
    const { seed, size, fpBits: srcFp, colBits: srcBits, luts } = this;
    return { seed, size, pilots, fp, srcFp, cols, srcBits, luts };
  }

  get(key: string, col = 0): number {
    hashKey(key);
    return this.found(col);
  }

  get2(x: string, y: string, col = 0): number {
    hash2(x, y);
    return this.found(col);
  }

  get3(x: string, y: string, z: string, col = 0): number {
    hash3(x, y, z);
    return this.found(col);
  }

  private found(col: number): number {
    const b = PerfectTable.bucket(this.seed, this.nb);
    const s = PerfectTable.slot(
      getBits(this.pilots, b * this.pilotBits, this.pilotBits),
      this.seed,
      this.ns,
    );
    const pos = s * this.recBits;
    if (getBits(this.recs, pos, this.fpBits) !== (h2 >>> (32 - this.fpBits) || 1)) return 0;
    let off = this.fpBits;
    for (let c = 0; c < col; c++) off += this.colBits[c]!;
    return this.luts[col]![getBits(this.recs, pos + off, this.colBits[col]!)]!;
  }

  get bytes(): number {
    return this.pilots.byteLength + this.recs.byteLength;
  }
}

/** 每槽的完整雜湊 (h1, h2)；空槽兩個都是 0 */
export interface SlotKeys {
  k1: Uint32Array;
  k2: Uint32Array;
}

/** fusePos 算出的四個格位（模組變數，查詢不配置） */
const pos = new Uint32Array(4);

/**
 * 鍵 (h1, h2) 的四個格位：第一格落在 [0, scl)，其餘三格依序在後面三段裡、段內位置由 y、z 決定。
 * 段長 L 是 2 的冪、不超過 2^16（y 的高低 16 位元各給一格）。native/src/lm.rs Fuse::found 同一套算法。
 */
function fusePos(seed: number, L: number, scl: number): void {
  const x = fmix((h1 ^ seed) >>> 0);
  const y = fmix((h2 ^ x) >>> 0);
  const z = fmix((y ^ 0x9e3779b9) >>> 0);
  const m = L - 1;
  const p = pick(x, scl);
  pos[0] = p;
  pos[1] = (p + L) ^ (y & m);
  pos[2] = (p + 2 * L) ^ ((y >>> 16) & m);
  pos[3] = (p + 3 * L) ^ (z & m);
}

/**
 * binary fuse 4 路 static function（lm.bo.bin 第 3 版；Graf & Lemire 2022 的 binary fuse filter，
 * 每格存整筆紀錄而不只指紋）：鍵的四格紀錄 XOR 起來＝那個鍵的紀錄（指紋‖欄 0‖欄 1…，同 PackedTable）。
 * 格數約 1.075 × 鍵數，沒有位移值、沒有空槽；查詢讀四處，彼此不相依（PackedTable 先讀位移值才知道槽在哪）。
 * 查不存在的鍵：XOR 出來的指紋是亂的，約 1/2^fpBits 誤中（與 PackedTable 實測相同），誤中時各欄碼也是亂的，
 * 所以碼本補到 2^欄位元數格（補的是 0＝沒存）。只能從有完整雜湊的表建（PerfectTable.keys），之後唯讀。
 */
export class FuseTable implements CountTable {
  readonly recBits: number;

  constructor(
    readonly ncols: number,
    readonly size: number,
    readonly seed: number,
    /** 段長（2 的冪） */
    readonly segLen: number,
    /** 第一格的範圍＝段數 × 段長；總格數 scl + 3·segLen */
    readonly scl: number,
    readonly fpBits: number,
    readonly colBits: number[],
    readonly recs: Uint8Array,
    readonly luts: Float64Array[],
  ) {
    this.recBits = colBits.reduce((s, b) => s + b, fpBits);
  }

  /** 把 PackedTable 的每筆紀錄原樣放進 fuse 表；keys 是 t 每槽的完整雜湊（同槽位） */
  static from(t: PackedTable, keys: SlotKeys): FuseTable {
    const R = t.recBits;
    // XOR 用 JS 的 32 位元運算
    if (R > 32) throw new Error(`第 3 版每筆最多 32 位元，這張表 ${R}`);
    const slots: number[] = [];
    for (let s = 0; s < t.ns; s++) if (getBits(t.recs, s * R, t.fpBits)) slots.push(s);
    const n = slots.length;
    // 段長與格數比例照 binary fuse 原作者的 4 路參數（xor_singleheader）；鍵很少時比例放大
    const L =
      2 ** Math.min(16, Math.max(0, Math.floor(Math.log(Math.max(n, 2)) / Math.log(2.91) - 0.5)));
    const factor = n < 2 ? 4 : Math.max(1.075, 0.77 + (0.305 * Math.log(600000)) / Math.log(n));
    const scl = Math.max(1, Math.ceil(Math.round(n * factor) / L) - 3) * L;
    const cells = scl + 3 * L;
    const P = new Uint32Array(4 * n);
    const cnt = new Uint32Array(cells);
    const xr = new Uint32Array(cells);
    const queue = new Uint32Array(cells);
    const order = new Uint32Array(n);
    const at = new Uint32Array(n);
    for (let tries = 0, seed = 0x5bd1e995; tries < 100; tries++, seed = fmix(seed + 1)) {
      cnt.fill(0);
      xr.fill(0);
      for (let i = 0; i < n; i++) {
        h1 = keys.k1[slots[i]!]!;
        h2 = keys.k2[slots[i]!]!;
        fusePos(seed, L, scl);
        for (let j = 0; j < 4; j++) {
          const p = pos[j]!;
          P[4 * i + j] = p;
          cnt[p]!++;
          xr[p]! ^= i;
        }
      }
      // peeling：反覆拿掉「只剩一個鍵」的格，那個鍵就由這格決定
      let qn = 0;
      for (let c = 0; c < cells; c++) if (cnt[c] === 1) queue[qn++] = c;
      let done = 0;
      while (qn) {
        const c = queue[--qn]!;
        if (cnt[c] !== 1) continue;
        const i = xr[c]!;
        order[done] = i;
        at[done++] = c;
        for (let j = 0; j < 4; j++) {
          const p = P[4 * i + j]!;
          xr[p]! ^= i;
          if (--cnt[p]! === 1) queue[qn++] = p;
        }
      }
      if (done < n) continue; // 有環（兩鍵四格相同等）：換 seed 重來
      // 倒序填值：後拿掉的鍵的格不會再被先拿掉的鍵改到
      const V = new Uint32Array(cells);
      for (let d = n - 1; d >= 0; d--) {
        const i = order[d]!;
        const c = at[d]!;
        let v = getBits(t.recs, slots[i]! * R, R);
        for (let j = 0; j < 4; j++) if (P[4 * i + j] !== c) v ^= V[P[4 * i + j]!]!;
        V[c] = v;
      }
      const recs = packedBytes(cells, R);
      for (let c = 0; c < cells; c++) if (V[c]) setBits(recs, c * R, R, V[c]!);
      const luts = t.luts.map((l, c) => {
        const a = new Float64Array(2 ** t.colBits[c]!);
        a.set(l);
        return a;
      });
      return new FuseTable(t.ncols, n, seed, L, scl, t.fpBits, t.colBits, recs, luts);
    }
    throw new Error(`fuse 表 ${n} 筆建不起來（100 個 seed 都失敗）`);
  }

  get(key: string, col = 0): number {
    hashKey(key);
    return this.found(col);
  }

  get2(x: string, y: string, col = 0): number {
    hash2(x, y);
    return this.found(col);
  }

  get3(x: string, y: string, z: string, col = 0): number {
    hash3(x, y, z);
    return this.found(col);
  }

  private found(col: number): number {
    fusePos(this.seed, this.segLen, this.scl);
    const R = this.recBits;
    const r = this.recs;
    const v =
      (getBits(r, pos[0]! * R, R) ^
        getBits(r, pos[1]! * R, R) ^
        getBits(r, pos[2]! * R, R) ^
        getBits(r, pos[3]! * R, R)) >>>
      0;
    if (v % 2 ** this.fpBits !== (h2 >>> (32 - this.fpBits) || 1)) return 0;
    let off = this.fpBits;
    for (let c = 0; c < col; c++) off += this.colBits[c]!;
    return this.luts[col]![Math.floor(v / 2 ** off) % 2 ** this.colBits[col]!]!;
  }

  get bytes(): number {
    return this.recs.byteLength;
  }
}
