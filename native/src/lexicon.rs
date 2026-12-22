//! 讀音 → 詞 索引 lexicon.bin 的唯讀移植（packages/core/src/lexicon.ts LexiconIndex.fromBytes）。
//! 執行中新增的詞（使用者造詞、挖詞）放在疊加層，語意同 LexiconIndex.add：接在該讀音清單最後。
use crate::lm::Mapping;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;

pub struct Lexicon {
    syl_id: HashMap<String, u16>,
    /// 所有詞以換行串在一起；第 i 個詞是 text[start(i)..start(i+1)-1]。
    /// text、rd、rd_off、wl、w_off、poly_set 的字串，以及第 3 版的 wbase、wdelta、slots 直接指進 lexicon.bin 的映射
    /// （不算私有記憶體，約 7.5MB）；'static 是假的，只在 _map 活著時有效，不能拿出 Lexicon 外（同 lm.rs Table）
    text: &'static str,
    /// 詞的起點（詞數＋1 個，最後一個是結尾＋1）＝wbase[i / 64] + wdelta[i]：
    /// 一塊 64 個詞跨不到 64KB，u16 就夠（一詞一個 u32 要 1MB）。第 2 版的檔載入時建（Owned）
    wbase: Cow<'static, [u32]>,
    wdelta: Cow<'static, [u16]>,
    rd: &'static [u16],
    rd_off: &'static [u32],
    wl: &'static [u32],
    w_off: &'static [u32],
    /// 讀音 → 鍵編號的開放定址表，負載約 0.8：槽＝鍵編號＋1（kmask 內的低位）｜雜湊的其餘高位，0＝空。
    /// 先比雜湊高位，查不到的讀音（L3 每句幾千次）幾乎不用去讀 rd。TS 寫檔時建（同一種表），第 2 版的檔載入時建
    slots: Cow<'static, [u32]>,
    kmask: u32,
    /// 第 i 個詞是不是破音單字（有多個讀音的單字）
    pub poly: Vec<bool>,
    /// 破音單字 → 主讀音（詞典的第一個讀音）
    poly_set: HashMap<&'static str, &'static str>,
    /// 疊加層：基本詞典沒有的詞（編號接在基本詞後面）
    added: Vec<String>,
    /// 加詞時查詞編號用：基本詞依字串排序的編號（第一次加詞才建；None＝還沒建，
    /// 空＝詞典的詞本來就依 UTF-8 排好、不重複（lexbin 這樣建），編號本身就是順序，不用多佔約 1MB）、
    /// 疊加層的詞 → 編號
    by_text: Option<Vec<u32>>,
    added_id: HashMap<String, u32>,
    /// 已有讀音的新詞（鍵編號 → 詞編號）、全新讀音（音節編號 → 詞編號）
    extra_by_key: HashMap<usize, Vec<u32>>,
    extra_new: HashMap<Vec<u16>, Vec<u32>>,
    /// 欄位依宣告順序 drop：映射最後
    _map: Mapping,
}

fn hash_ids(ids: &[u16]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &i in ids {
        h = (h ^ i as u32).wrapping_mul(0x0100_0193);
    }
    h ^ (h >> 15)
}

/// 槽裡鍵編號＋1 佔的低位（n＝鍵數）
fn key_mask(n: usize) -> u32 {
    u32::MAX
        .checked_shr((n as u32).leading_zeros())
        .unwrap_or(0)
}

/// 讀音雜湊表（第 2 版的檔載入時建；第 3 版 TS LexiconIndex 建好存在檔裡）。查到的鍵與表的大小、排法無關
pub(crate) fn build_slots(rd: &[u16], rd_off: &[u32]) -> Vec<u32> {
    let n = rd_off.len() - 1;
    let cap = n + n / 4 + 1;
    let kmask = key_mask(n);
    let mut slots = vec![0u32; cap];
    for k in 0..n {
        let h = hash_ids(&rd[rd_off[k] as usize..rd_off[k + 1] as usize]);
        let mut i = h as usize % cap;
        while slots[i] != 0 {
            i = if i + 1 == cap { 0 } else { i + 1 };
        }
        slots[i] = (h & !kmask) | (k as u32 + 1);
    }
    slots
}

/// 詞的起點 (wbase, wdelta)（第 2 版的檔載入時建；第 3 版存在檔裡）
pub(crate) fn word_starts(text: &str) -> (Vec<u32>, Vec<u16>) {
    let (mut wbase, mut wdelta) = (vec![], vec![]);
    let mut add_start = |o: usize| {
        if wdelta.len() % 64 == 0 {
            wbase.push(o as u32);
        }
        let d = o - *wbase.last().unwrap() as usize;
        wdelta.push(u16::try_from(d).expect("lexicon.bin：64 個詞超過 64KB"));
    };
    add_start(0);
    if !text.is_empty() {
        for (i, _) in text.match_indices('\n') {
            add_start(i + 1);
        }
        add_start(text.len() + 1);
    }
    (wbase, wdelta)
}

impl Lexicon {
    pub fn load(path: &str) -> Result<Lexicon, String> {
        let (map, len) = Mapping::open(path)?;
        let buf: &'static [u8] = unsafe { std::slice::from_raw_parts(map.0, len) };
        // 第 3 版多存 slots、wbase、wdelta 三段（lexbin.ts）；第 2 版照樣讀，載入時建
        let v3 = match buf.get(..8) {
            Some(b"ZYLEX003") => true,
            Some(b"ZYLEX002") => false,
            _ => return Err(format!("{path} 不是詞典索引格式")),
        };
        let cut = || format!("{path}：詞典索引檔被截斷");
        let hlen = u32::from_le_bytes(buf.get(8..12).ok_or_else(cut)?.try_into().unwrap()) as usize;
        let head = buf.get(12..12 + hlen).ok_or_else(cut)?;
        let layout: Value = serde_json::from_slice(head).map_err(|e| e.to_string())?;
        let base = (12 + hlen).div_ceil(4) * 4;
        let seg = |name: &str| -> Result<&'static [u8], String> {
            let at = |i: usize| layout[name][i].as_u64().map(|x| x as usize);
            let (o, n) = at(0)
                .zip(at(1))
                .ok_or_else(|| format!("{path}：缺 {name} 段"))?;
            let o = base.checked_add(o).ok_or_else(cut)?;
            buf.get(o..o.checked_add(n).ok_or_else(cut)?)
                .ok_or_else(cut)
        };
        let text_of = |name: &str| -> Result<&'static str, String> {
            std::str::from_utf8(seg(name)?).map_err(|e| format!("{path}：{name} 段 {e}"))
        };
        let lines = |name: &str| -> Result<Vec<&str>, String> {
            let s = text_of(name)?;
            Ok(if s.is_empty() {
                vec![]
            } else {
                s.split('\n').collect()
            })
        };
        // 映射起點按頁對齊、各段 4 位元組對齊（toBytes），typed view 直接指進去
        fn cast<T>(b: &'static [u8]) -> &'static [T] {
            assert_eq!(b.as_ptr() as usize % std::mem::align_of::<T>(), 0);
            unsafe { std::slice::from_raw_parts(b.as_ptr() as *const T, b.len() / size_of::<T>()) }
        }

        let syl_id = lines("syllables")?
            .iter()
            .enumerate()
            .map(|(i, s)| (s.to_string(), i as u16))
            .collect();
        let poly_set = lines("poly")?
            .iter()
            .filter_map(|l| l.split_once('\t'))
            .collect();
        // 直接沿用 words 段（換行分隔），不逐詞複製
        let text = text_of("words")?;
        let rd: &[u16] = cast(seg("rd")?);
        let rd_off: &[u32] = cast(seg("rdOff")?);
        let n = rd_off.len().checked_sub(1).ok_or_else(cut)?;
        let (wbase, wdelta, slots) = if v3 {
            let (b, d, s): (&[u32], &[u16], &[u32]) = (
                cast(seg("wbase")?),
                cast(seg("wdelta")?),
                cast(seg("slots")?),
            );
            // 詞起點對不上 text 會切出亂碼。表沒有空槽 find_key 會繞不出來（PIME 後端卡住），
            // 槽裡的讀音編號越界會 panic：掃一次表（約 1MB、1ms 內）
            let end = if text.is_empty() { 0 } else { text.len() + 1 };
            let km = key_mask(n);
            if s.len() != n + n / 4 + 1
                || !s.contains(&0)
                || s.iter()
                    .any(|&x| x != 0 && !(1..=n).contains(&((x & km) as usize)))
                || b.len() != d.len().div_ceil(64)
                || d.last()
                    .map(|&x| b[(d.len() - 1) / 64] as usize + x as usize)
                    != Some(end)
            {
                return Err(format!("{path}：詞典索引的表和內容對不上"));
            }
            (Cow::Borrowed(b), Cow::Borrowed(d), Cow::Borrowed(s))
        } else {
            let (b, d) = word_starts(text);
            (
                Cow::Owned(b),
                Cow::Owned(d),
                Cow::Owned(build_slots(rd, rd_off)),
            )
        };
        let mut lex = Lexicon {
            syl_id,
            text,
            wbase,
            wdelta,
            rd,
            rd_off,
            wl: cast(seg("wl")?),
            w_off: cast(seg("wOff")?),
            slots,
            kmask: key_mask(n),
            poly: vec![],
            poly_set,
            added: vec![],
            by_text: None,
            added_id: HashMap::new(),
            extra_by_key: HashMap::new(),
            extra_new: HashMap::new(),
            _map: map,
        };
        lex.poly = (0..lex.base_count() as u32)
            .map(|i| {
                let w = lex.word(i);
                w.len() <= 4 && w.chars().count() == 1 && lex.poly_set.contains_key(w)
            })
            .collect();
        Ok(lex)
    }

    fn base_count(&self) -> usize {
        self.wdelta.len() - 1
    }

    fn start(&self, i: usize) -> usize {
        self.wbase[i / 64] as usize + self.wdelta[i] as usize
    }

    /// 詞數（含疊加層新增的）
    pub fn word_count(&self) -> usize {
        self.base_count() + self.added.len()
    }

    pub fn word(&self, i: u32) -> &str {
        let i = i as usize;
        if i < self.base_count() {
            &self.text[self.start(i)..self.start(i + 1) - 1]
        } else {
            &self.added[i - self.base_count()]
        }
    }

    /// 破音單字（有多個讀音的單字）
    pub fn is_poly(&self, i: u32) -> bool {
        match self.poly.get(i as usize) {
            Some(&p) => p,
            None => {
                let w = self.word(i);
                w.chars().count() == 1 && self.poly_set.contains_key(w)
            }
        }
    }

    /// 破音單字的主讀音（不是破音單字回 None）
    pub fn poly_main(&self, w: &str) -> Option<&str> {
        self.poly_set.get(w).copied()
    }

    /// 最長讀音的音節數
    pub fn max_span(&self) -> usize {
        self.rd_off
            .windows(2)
            .map(|w| (w[1] - w[0]) as usize)
            .chain(self.extra_new.keys().map(Vec::len))
            .max()
            .unwrap_or(1)
            .max(1)
    }

    fn to_ids(&self, reading: &[String]) -> Option<Vec<u16>> {
        reading
            .iter()
            .map(|s| self.syl_id.get(s).copied())
            .collect()
    }

    fn find_key(&self, ids: &[u16]) -> Option<usize> {
        let cap = self.slots.len();
        let h = hash_ids(ids);
        let mut i = h as usize % cap;
        loop {
            let s = self.slots[i];
            if s == 0 {
                return None;
            }
            if (s ^ h) & !self.kmask == 0 {
                let k = (s & self.kmask) as usize - 1;
                if self.rd[self.rd_off[k] as usize..self.rd_off[k + 1] as usize] == *ids {
                    return Some(k);
                }
            }
            i = if i + 1 == cap { 0 } else { i + 1 };
        }
    }

    /// 讀音的前 cap 個詞編號（高頻在前；疊加層的接在後面）
    pub fn each(&self, reading: &[String], cap: usize, mut f: impl FnMut(u32)) {
        let Some(ids) = self.to_ids(reading) else {
            return;
        };
        let extra = match self.find_key(&ids) {
            Some(k) => {
                let lo = self.w_off[k] as usize;
                let hi = (self.w_off[k + 1] as usize).min(lo.saturating_add(cap));
                for &w in &self.wl[lo..hi] {
                    f(w);
                }
                self.extra_by_key.get(&k).map(|x| (x, cap - (hi - lo)))
            }
            None => self.extra_new.get(&ids).map(|x| (x, cap)),
        };
        if let Some((x, left)) = extra {
            for &w in x.iter().take(left) {
                f(w);
            }
        }
    }

    pub fn has(&self, reading: &[String], word: &str) -> bool {
        let mut found = false;
        self.each(reading, usize::MAX, |w| found |= self.word(w) == word);
        found
    }

    /// 詞字串的編號（基本詞典或疊加層）。線性掃描每次約 1ms，載入幾千個使用者詞要好幾秒，所以二分搜尋
    fn find_word(&mut self, word: &str) -> Option<u32> {
        let n = self.base_count() as u32;
        if self.by_text.is_none() {
            let sorted = (1..n).all(|i| self.word(i - 1) < self.word(i));
            self.by_text = Some(if sorted {
                vec![]
            } else {
                let mut ids: Vec<u32> = (0..n).collect();
                ids.sort_unstable_by(|&a, &b| self.word(a).cmp(self.word(b)));
                ids
            });
        }
        let found = match self.by_text.as_deref().unwrap() {
            // 恆等排列：直接對詞編號二分（不重複，找到的就是唯一那個）
            [] => {
                let (mut lo, mut hi) = (0, n);
                while lo < hi {
                    let m = lo + (hi - lo) / 2;
                    match self.word(m).cmp(word) {
                        std::cmp::Ordering::Less => lo = m + 1,
                        std::cmp::Ordering::Greater => hi = m,
                        std::cmp::Ordering::Equal => return Some(m),
                    }
                }
                None
            }
            ids => ids
                .binary_search_by(|&i| self.word(i).cmp(word))
                .ok()
                .map(|k| ids[k]),
        };
        found.or_else(|| self.added_id.get(word).copied())
    }

    /// 執行中新增一個詞（接在該讀音清單最後）。已存在就不動
    pub fn add(&mut self, reading: &[String], word: &str) {
        if self.has(reading, word) {
            return;
        }
        for s in reading {
            if !self.syl_id.contains_key(s) {
                let id = self.syl_id.len() as u16;
                self.syl_id.insert(s.clone(), id);
            }
        }
        let w = self.find_word(word).unwrap_or_else(|| {
            self.added.push(word.to_string());
            let id = self.word_count() as u32 - 1;
            self.added_id.insert(word.to_string(), id);
            id
        });
        let ids = self.to_ids(reading).unwrap();
        match self.find_key(&ids) {
            Some(k) => self.extra_by_key.entry(k).or_default().push(w),
            None => self.extra_new.entry(ids).or_default().push(w),
        }
    }

    /// 拿掉執行中加的詞（學習資料頁的刪除）。基本詞典的詞拿不掉；詞字串留在疊加層，之後再加回來沿用同一個編號
    pub fn remove(&mut self, reading: &[String], word: &str) {
        let (Some(ids), Some(w)) = (self.to_ids(reading), self.find_word(word)) else {
            return;
        };
        let list = match self.find_key(&ids) {
            Some(k) => self.extra_by_key.get_mut(&k),
            None => self.extra_new.get_mut(&ids),
        };
        if let Some(l) = list {
            l.retain(|&x| x != w);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::testutil::lexicon;

    fn rd(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    fn words(l: &super::Lexicon, r: &str) -> Vec<String> {
        let mut out = vec![];
        l.each(&rd(r), usize::MAX, |w| out.push(l.word(w).to_string()));
        out
    }

    #[test]
    fn lookup_keeps_order_and_overlay() {
        let mut l = lexicon(
            &[
                ("ㄋㄧˇ", "你"),
                ("ㄋㄧˇ", "擬"),
                ("ㄋㄧˇ ㄏㄠˇ", "你好"),
                ("ㄏㄠˇ", "好"),
            ],
            &[("好", "ㄏㄠˇ")],
        );
        assert_eq!(words(&l, "ㄋㄧˇ"), ["你", "擬"]);
        assert!(words(&l, "ㄇㄚ").is_empty());
        assert_eq!(l.max_span(), 2);
        assert_eq!(l.word_count(), 4);
        let mut first = vec![];
        l.each(&rd("ㄋㄧˇ"), 1, |w| first.push(w));
        assert_eq!(first.len(), 1);
        // 破音單字
        let id = |l: &super::Lexicon, w: &str| {
            (0..l.word_count() as u32)
                .find(|&i| l.word(i) == w)
                .unwrap()
        };
        assert!(l.is_poly(id(&l, "好")) && !l.is_poly(id(&l, "你")));
        // 疊加層：接在該讀音最後；已有的詞沿用編號；全新讀音、全新音節也行
        l.add(&rd("ㄋㄧˇ"), "妳");
        l.add(&rd("ㄋㄧˇ"), "你");
        l.add(&rd("ㄏㄠˇ"), "你");
        l.add(&rd("ㄓㄨㄤˋ ㄊㄞˋ ㄌㄢˊ"), "狀態欄");
        assert_eq!(words(&l, "ㄋㄧˇ"), ["你", "擬", "妳"]);
        // 這份詞典的詞沒依 UTF-8 排序：走排序索引
        assert!(l.by_text.as_ref().is_some_and(|v| !v.is_empty()));
        assert_eq!(words(&l, "ㄏㄠˇ"), ["好", "你"]);
        assert!(l.has(&rd("ㄓㄨㄤˋ ㄊㄞˋ ㄌㄢˊ"), "狀態欄"));
        assert_eq!(l.max_span(), 3);
        assert_eq!(l.word_count(), 6);
        // 基本詞典的詞拿不掉，疊加層的可以
        l.remove(&rd("ㄋㄧˇ"), "你");
        l.remove(&rd("ㄋㄧˇ"), "妳");
        assert_eq!(words(&l, "ㄋㄧˇ"), ["你", "擬"]);
        l.add(&rd("ㄋㄧˇ"), "妳");
        assert_eq!(l.word_count(), 6);
    }

    #[test]
    fn v2_file_builds_tables_on_load() {
        let e = [
            ("ㄋㄧˇ", "你"),
            ("ㄋㄧˇ", "擬"),
            ("ㄏㄠˇ", "好"),
            ("ㄋㄧˇ ㄏㄠˇ", "你好"),
        ];
        let v2 = crate::testutil::lexicon_file(&e, &[], false);
        let v2 = super::Lexicon::load(v2.to_str().unwrap()).unwrap();
        let v3 = lexicon(&e, &[]);
        use std::borrow::Cow::{Borrowed, Owned};
        assert!(matches!((&v2.slots, &v3.slots), (Owned(_), Borrowed(_))));
        assert_eq!(
            (&v2.slots, &v2.wbase, &v2.wdelta),
            (&v3.slots, &v3.wbase, &v3.wdelta)
        );
        // 空詞典也讀得了
        assert_eq!(lexicon(&[], &[]).word_count(), 0);
    }

    #[test]
    fn v3_rejects_bad_slots_and_truncation() {
        let f = crate::testutil::lexicon_file(&[("ㄋㄧˇ", "你"), ("ㄏㄠˇ", "好")], &[], true);
        let buf = std::fs::read(&f).unwrap();
        let hlen = u32::from_le_bytes(buf[8..12].try_into().unwrap()) as usize;
        let h: serde_json::Value = serde_json::from_slice(&buf[12..12 + hlen]).unwrap();
        let o = (12 + hlen).div_ceil(4) * 4 + h["slots"][0].as_u64().unwrap() as usize;
        let n = h["slots"][1].as_u64().unwrap() as usize;
        let load = |b: &[u8]| {
            let g = crate::testutil::temp_file("lexicon.bin");
            std::fs::write(&g, b).unwrap();
            super::Lexicon::load(g.to_str().unwrap())
        };
        // 沒有空槽（find_key 會繞不出來）、讀音編號越界：載入就回錯
        for v in [1u32, 3] {
            let mut b = buf.clone();
            for c in b[o..o + n].chunks_mut(4) {
                c.copy_from_slice(&v.to_le_bytes());
            }
            assert!(load(&b).is_err());
        }
        // 截斷：回錯，不 panic
        assert!(load(&buf[..buf.len() - 8]).is_err());
        assert!(load(&buf[..10]).is_err());
    }

    #[test]
    fn add_reuses_id_of_sorted_base_word() {
        // 詞依 UTF-8 排好（lexbin 的輸出）：不建 by_text，直接對編號二分
        let mut l = lexicon(&[("ㄋㄧˇ", "你"), ("ㄅㄚ", "八"), ("ㄏㄠˇ", "好")], &[]);
        l.add(&rd("ㄏㄠˋ"), "好");
        l.add(&rd("ㄋㄧˇ"), "妳");
        assert_eq!(l.word_count(), 4);
        assert_eq!(words(&l, "ㄏㄠˋ"), ["好"]);
        assert_eq!(words(&l, "ㄋㄧˇ"), ["你", "妳"]);
        assert!(l.by_text.as_ref().is_some_and(Vec::is_empty));
    }
}
