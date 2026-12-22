//! 退回式語言模型 lm.bo.bin（第 2 版，ZYLMBO02）的唯讀移植：packages/lm/src/backoff.ts（BackoffLM）
//! 與 hashtable.ts（雜湊、PackedTable）。雜湊逐 UTF-16 碼元餵入（JS charCodeAt），結果與 TS 逐位元相同。
use serde_json::Value;
use std::os::windows::io::AsRawHandle;

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileMappingW(f: isize, sa: usize, prot: u32, hi: u32, lo: u32, name: usize) -> isize;
    fn MapViewOfFile(m: isize, access: u32, hi: u32, lo: u32, n: usize) -> *const u8;
    fn UnmapViewOfFile(p: *const u8) -> i32;
    fn CloseHandle(h: isize) -> i32;
    fn PrefetchVirtualMemory(proc_: isize, n: usize, ranges: *const Range, flags: u32) -> i32;
}

/// WIN32_MEMORY_RANGE_ENTRY
#[repr(C)]
struct Range(*const u8, usize);

/// 唯讀映射整個檔案：頁面算檔案映射（可共用、閒置時 Windows 可以修剪），不算私有記憶體。
/// drop 時解除映射。lm.bo.bin、lexicon.bin 共用
pub(crate) struct Mapping(pub(crate) *const u8);

impl Mapping {
    pub(crate) fn open(path: &str) -> Result<(Mapping, usize), String> {
        let f = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
        let len = f.metadata().map_err(|e| e.to_string())?.len() as usize;
        const PAGE_READONLY: u32 = 2;
        const FILE_MAP_READ: u32 = 4;
        unsafe {
            let m = CreateFileMappingW(f.as_raw_handle() as isize, 0, PAGE_READONLY, 0, 0, 0);
            if m == 0 {
                return Err(format!("{path}: CreateFileMapping 失敗"));
            }
            let p = MapViewOfFile(m, FILE_MAP_READ, 0, 0, 0);
            CloseHandle(m); // 映射本身由 view 撐著
            if p.is_null() {
                return Err(format!("{path}: MapViewOfFile 失敗"));
            }
            // 很久沒用時檔案已不在快取，第一句解碼會一頁一頁從硬碟讀（2026-12-21 冷啟動最慢一鍵 128ms）。
            // 先把整個檔排成循序預讀：非同步、不進工作集、不算私有記憶體；失敗就照舊按需讀
            PrefetchVirtualMemory(-1, 1, &Range(p, len), 0);
            Ok((Mapping(p), len))
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe { UnmapViewOfFile(self.0) };
    }
}

fn fmix(mut h: u32) -> u32 {
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ (h >> 16)
}

/// hashtable.ts 的 feed／feedCode／finish
#[derive(Clone, Copy)]
pub struct Hasher {
    a: u32,
    b: u32,
    len: u32,
}

impl Hasher {
    fn new() -> Self {
        Hasher {
            a: 0x811c_9dc5,
            b: 0,
            len: 0,
        }
    }
    fn code(&mut self, c: u32) {
        self.a = (self.a ^ c).wrapping_mul(0x0100_0193);
        self.b = self.b.wrapping_mul(31).wrapping_add(c);
        self.len += 1;
    }
    fn finish(self) -> (u32, u32) {
        let h1 = fmix(self.a);
        (if h1 == 0 { 1 } else { h1 }, fmix(self.b ^ self.len))
    }
}

/// 可餵進雜湊的鍵片段：詞（&str）或單字（char）
pub trait Feed {
    fn feed(&self, h: &mut Hasher);
}
impl Feed for str {
    fn feed(&self, h: &mut Hasher) {
        for c in self.encode_utf16() {
            h.code(c as u32);
        }
    }
}
impl Feed for char {
    fn feed(&self, h: &mut Hasher) {
        let mut b = [0u16; 2];
        for c in self.encode_utf16(&mut b) {
            h.code(*c as u32);
        }
    }
}

fn hash1<T: Feed + ?Sized>(x: &T) -> (u32, u32) {
    let mut h = Hasher::new();
    x.feed(&mut h);
    h.finish()
}
/// `${x} ${y}`
fn hash2<T: Feed + ?Sized>(x: &T, y: &T) -> (u32, u32) {
    let mut h = Hasher::new();
    x.feed(&mut h);
    h.code(32);
    y.feed(&mut h);
    h.finish()
}
/// `${x} ${y}\t${z}`
fn hash3<T: Feed + ?Sized>(x: &T, y: &T, z: &T) -> (u32, u32) {
    let mut h = Hasher::new();
    x.feed(&mut h);
    h.code(32);
    y.feed(&mut h);
    h.code(9);
    z.feed(&mut h);
    h.finish()
}

/// JS 的 Math.floor((h * n) / 2^32)：用 f64 算（h·n 可能超過 2^53，整數算法在進位邊界會差一）
fn pick(h: u32, n: usize) -> usize {
    ((h as f64) * (n as f64) / 4294967296.0).floor() as usize
}

/// 位元緊密的陣列（低位元在前）。切片從陣列起點一路到檔尾：一次讀 8 位元組，
/// 讀過陣列尾的位元會被遮掉（第 1 版的陣列沒有補 0，後面接的是別的陣列或碼本）
struct Bits(&'static [u8]);

impl Bits {
    /// 從第 pos 位元起的 n 位元（n ≤ 57）
    fn get(&self, pos: usize, n: u32) -> u64 {
        let i = pos >> 3;
        let w = u64::from_le_bytes(self.0[i..i + 8].try_into().unwrap());
        (w >> (pos & 7)) & ((1u64 << n) - 1)
    }
}

/// 一個欄位：第 i 筆在 bits 的第 i·stride+off 位元起、n 位元
struct Field {
    bits: Bits,
    stride: usize,
    off: usize,
    n: u32,
}

impl Field {
    fn get(&self, i: usize) -> u64 {
        self.bits.get(i * self.stride + self.off, self.n)
    }
}

/// 最小完美雜湊表（hashtable.ts PackedTable／PerfectTable），陣列直接指進模型檔的映射。
/// 第 2 版每槽一筆紀錄（指紋、欄 0、欄 1… 同一處）；第 1 版指紋、各欄是各自的陣列。指紋 0＝空槽。
/// 'static 是假的：只在擁有映射的 BackoffLm 活著時有效，不能拿出 BackoffLm 外
struct Table {
    seed: u32,
    nb: usize,
    ns: usize,
    pilots: Field,
    fp: Field,
    cols: Vec<Field>,
    luts: Vec<&'static [f64]>,
}

impl Table {
    fn found(&self, (h1, h2): (u32, u32), col: usize) -> f64 {
        let b = pick(fmix(h2 ^ self.seed), self.nb);
        let p = self.pilots.get(b) as u32;
        let s = pick(
            fmix(h1 ^ (p + 1).wrapping_mul(0x9e37_79b1) ^ self.seed),
            self.ns,
        );
        // 指紋＝h2 的高 n 位元（0 改成 1）；第 1 版 16 位元時就是 (h2 >> 16).max(1)
        if self.fp.get(s) != ((h2 as u64) >> (32 - self.fp.n)).max(1) {
            return 0.0;
        }
        self.luts[col][self.cols[col].get(s) as usize]
    }
}

struct Expert {
    uni: Table,
    bi: Table,
    tri: Table,
    unseen: f64,
}

impl Expert {
    /// BackoffLM.logProb：表裡的機率都是負的，查不到回 0；退回權重查不到也是 0（α=1）
    fn log_prob<T: Feed + ?Sized>(&self, w: &T, c1: &T, c2: &T) -> f64 {
        // 有存的三元，其上下文二元一定有存：上下文沒有就不查三元表（擋掉指紋誤中，TS 同）
        let mut a = 0.0;
        let ctx = hash2(c1, c2);
        if self.bi.found(ctx, 0) != 0.0 {
            let p3 = self.tri.found(hash3(c1, c2, w), 0);
            if p3 != 0.0 {
                return p3;
            }
            a = self.bi.found(ctx, 1);
        }
        let p2 = self.bi.found(hash2(c2, w), 0);
        if p2 != 0.0 {
            return a + p2;
        }
        a += self.uni.found(hash1(c2), 1);
        let p1 = self.uni.found(hash1(w), 0);
        a + if p1 != 0.0 { p1 } else { self.unseen }
    }
}

pub struct BackoffLm {
    word: Expert,
    char: Expert,
    /// 欄位依宣告順序 drop：表先、映射最後
    _map: Mapping,
}

impl BackoffLm {
    pub fn word_log_prob(&self, w: &str, w1: &str, w2: &str) -> f64 {
        self.word.log_prob(w, w1, w2)
    }

    /// 詞的一元 log 機率（不看上下文）；沒存回 unseen
    pub fn word_unigram(&self, w: &str) -> f64 {
        let p = self.word.uni.found(hash1(w), 0);
        if p != 0.0 {
            p
        } else {
            self.word.unseen
        }
    }

    /// 詞一元表裡有這個詞（TS BackoffLM.knowsWord）
    pub fn knows_word(&self, w: &str) -> bool {
        self.word.uni.found(hash1(w), 0) != 0.0
    }

    pub fn char_sequence_log_prob(&self, word: &str, (mut c1, mut c2): (char, char)) -> f64 {
        let mut sum = 0.0;
        for ch in word.chars() {
            sum += self.char.log_prob(&ch, &c1, &c2);
            c1 = c2;
            c2 = ch;
        }
        sum
    }

    /// BackoffLM.save 的格式：magic、u32 標頭長度、JSON 標頭，之後是 8 位元組對齊的陣列。
    /// 讀第 2 版（ZYLMBO02，位元緊密）與第 1 版（ZYLMBO01）：安裝後換回上一版時，
    /// 還在跑的新執行檔會在閒置卸載後讀到舊模型（native/pime/install.ps1 -Rollback）
    pub fn load(path: &str) -> Result<BackoffLm, String> {
        let (map, len) = Mapping::open(path)?;
        // 映射起點按頁對齊，檔內陣列 8 位元組對齊，typed view 可以直接指進去
        let buf: &'static [u8] = unsafe { std::slice::from_raw_parts(map.0, len) };
        let v2 = match buf.get(..8) {
            Some(b"ZYLMBO02") => true,
            Some(b"ZYLMBO01") => false,
            _ => return Err(format!("{path} 不是退回式模型")),
        };
        let hlen = u32::from_le_bytes(buf[8..12].try_into().unwrap()) as usize;
        let h: Value = serde_json::from_slice(&buf[12..12 + hlen]).map_err(|e| e.to_string())?;
        let base = (12 + hlen).div_ceil(8) * 8;
        let bad = || format!("{path}：表的長度或位元數不合");
        // 陣列 → (檔內起點, 位元組數)
        let blob = |b: &Value| -> Result<(usize, usize), String> {
            let o = base + b[0].as_u64().ok_or_else(bad)? as usize;
            let n = b[1].as_u64().ok_or_else(bad)? as usize;
            if o + n > len {
                return Err(bad());
            }
            Ok((o, n))
        };
        // count 筆、每筆 stride 位元（從 off 起 n 位元）：要裝得進陣列，讀最後一筆的 8 位元組不能超過檔尾
        let field = |b: &Value, count: usize, stride: usize, off: usize, n: u32| {
            let (o, bytes) = blob(b)?;
            let last = count.max(1) - 1;
            let end = last * stride + off + n as usize;
            if n > 57 || end > bytes * 8 || o + (last * stride + off) / 8 + 8 > len {
                return Err(bad());
            }
            Ok(Field {
                bits: Bits(&buf[o..]),
                stride,
                off,
                n,
            })
        };
        let lut = |b: &Value| -> Result<&'static [f64], String> {
            let (o, n) = blob(b)?;
            let p = buf[o..].as_ptr();
            assert_eq!(p as usize % 8, 0);
            Ok(unsafe { std::slice::from_raw_parts(p as *const f64, n / 8) })
        };
        let num = |t: &Value, k: &str| t[k].as_u64().ok_or_else(bad).map(|x| x as usize);
        let table = |t: &Value| -> Result<Table, String> {
            let luts = t["luts"].as_array().ok_or_else(bad)?;
            let luts: Vec<&'static [f64]> = luts.iter().map(lut).collect::<Result<_, _>>()?;
            let (nb, ns, pilots, fp, cols);
            if v2 {
                (nb, ns) = (num(t, "nb")?, num(t, "ns")?);
                let pb = num(t, "pilotBits")?;
                pilots = field(&t["pilots"], nb, pb, 0, pb as u32)?;
                let fb = num(t, "fpBits")?;
                let cb: Vec<usize> = t["colBits"]
                    .as_array()
                    .ok_or_else(bad)?
                    .iter()
                    .map(|n| n.as_u64().map(|n| n as usize).ok_or_else(bad))
                    .collect::<Result<_, _>>()?;
                let rb = fb + cb.iter().sum::<usize>();
                if !(1..=32).contains(&fb) {
                    return Err(bad());
                }
                fp = field(&t["recs"], ns, rb, 0, fb as u32)?;
                let mut off = fb;
                cols = cb
                    .iter()
                    .map(|&n| {
                        off += n;
                        field(&t["recs"], ns, rb, off - n, n as u32)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
            } else {
                let a = t["arrays"].as_array().ok_or_else(bad)?;
                let fb = if t["fpBits"].as_u64() == Some(32) {
                    32
                } else {
                    16
                };
                let cb = num(t, "bits")?;
                if a.len() < 2 {
                    return Err(bad());
                }
                (nb, ns) = (blob(&a[0])?.1 / 2, blob(&a[1])?.1 / (fb / 8));
                pilots = field(&a[0], nb, 16, 0, 16)?;
                fp = field(&a[1], ns, fb, 0, fb as u32)?;
                cols = a[2..]
                    .iter()
                    .map(|c| field(c, ns, cb, 0, cb as u32))
                    .collect::<Result<Vec<_>, _>>()?;
            }
            if luts.len() != cols.len() {
                return Err(bad());
            }
            Ok(Table {
                seed: num(t, "seed")? as u32,
                nb,
                ns,
                pilots,
                fp,
                cols,
                luts,
            })
        };
        let expert = |x: &Value| -> Result<Expert, String> {
            Ok(Expert {
                uni: table(&x["uni"])?,
                bi: table(&x["bi"])?,
                tri: table(&x["tri"])?,
                unseen: x["unseen"].as_f64().ok_or_else(bad)?,
            })
        };
        Ok(BackoffLm {
            word: expert(&h["word"])?,
            char: expert(&h["char"])?,
            _map: map,
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bits_cross_byte_fields() {
        // 0b1010_1100、0b1111_1111：第 2 位元起 4 位元＝1011，第 6 位元起 4 位元跨位元組＝1110
        static B: [u8; 10] = [0b1010_1100, 0xff, 0, 0, 0, 0, 0, 0, 0, 0];
        let b = super::Bits(&B);
        assert_eq!(b.get(2, 4), 0b1011);
        assert_eq!(b.get(6, 4), 0b1110);
        assert_eq!(b.get(0, 0), 0);
        assert_eq!(b.get(8, 8), 0xff);
    }

    fn write(magic: &[u8], t: &str, data: usize) -> String {
        use crate::testutil::{pack, temp_file};
        let ex = format!(r#"{{"uni":{t},"bi":{t},"tri":{t},"unseen":-20}}"#);
        let f = temp_file("lm.bo.bin");
        let header = format!(r#"{{"word":{ex},"char":{ex}}}"#);
        std::fs::write(&f, pack(magic, &header, 8, &vec![0; data])).unwrap();
        f.to_str().unwrap().to_string()
    }

    #[test]
    fn loads_v1_and_rejects_bad_lengths() {
        // 第 1 版（換回上一版時會遇到）：讀得進來，全空的表每個查詢都是 unseen
        let v1 =
            r#"{"seed":0,"bits":8,"arrays":[[0,8],[8,8],[16,8],[24,8]],"luts":[[32,8],[32,8]]}"#;
        let lm = super::BackoffLm::load(&write(b"ZYLMBO01", v1, 48)).unwrap();
        assert_eq!(lm.word_log_prob("你", "", ""), -20.0);
        // 標頭說的槽數比紀錄陣列大：載入就回錯，不是查詢時才 panic
        let bad = r#"{"seed":0,"nb":1,"ns":100000,"pilotBits":0,"pilots":[0,9],"fpBits":12,"colBits":[4,3],"recs":[0,9],"luts":[[0,8],[0,8]]}"#;
        assert!(super::BackoffLm::load(&write(b"ZYLMBO02", bad, 16)).is_err());
    }
}
