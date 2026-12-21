//! 實驗指令（2026-10-30，有錯音節的單字更正）：
//!   zhuyin-native menu    選字視窗裡 L3 更正字的排法（engine.rs MenuRank）：輸出錯的位置，正解字排第幾
//!   zhuyin-native habit   模擬有固定打錯習慣的使用者：dev 句的更正讓 L3 學（Channel::learn），量 test 句
//!   zhuyin-native layers  每層耗時（2026-12-11）：大千逐鍵打評測句，分開計時 L1、L2、L3、L4/L5、refine、
//!                         引擎其餘、PIME 協定層、送出、載入（layers 函式的註解）
use crate::decode::{DecodeOptions, Decoder};
use crate::engine::{menu_order, MenuRank};
use crate::l3::Channel;
use crate::noise;
use std::collections::HashSet;

/// 排名統計：第一頁（前 9）、前 3、找不到、名次中位數
#[derive(Default)]
struct Ranks(Vec<Option<usize>>);

impl Ranks {
    fn line(&self) -> String {
        let n = self.0.len().max(1) as f64;
        let pct = |f: &dyn Fn(usize) -> bool| {
            100.0 * self.0.iter().filter(|r| r.is_some_and(f)).count() as f64 / n
        };
        let mut found: Vec<usize> = self.0.iter().flatten().copied().collect();
        found.sort();
        format!(
            "n={} 前3 {:.1}% 第一頁 {:.1}% 找不到 {:.1}% 中位數 {}",
            self.0.len(),
            pct(&|r| r < 3),
            pct(&|r| r < 9),
            100.0 * self.0.iter().filter(|r| r.is_none()).count() as f64 / n,
            found.get(found.len() / 2).map_or(-1, |&r| r as i64 + 1),
        )
    }
}

pub fn menu(dec: &Decoder, legal: &HashSet<String>, samples: &[crate::Sample]) {
    let ch = Channel::new(legal.clone(), Default::default());
    let ranks = [
        MenuRank::Cost,
        MenuRank::Unigram,
        MenuRank::Context,
        MenuRank::Promote,
    ];
    // [有錯輸入的打錯位置, 沒錯輸入的選錯位置] × 排法
    let mut st: [Vec<Ranks>; 2] = Default::default();
    for v in &mut st {
        v.resize_with(ranks.len(), Ranks::default);
    }
    for (i, s) in samples.iter().enumerate() {
        let truth: Vec<char> = s.text.chars().collect();
        if truth.len() != s.syllables.len() {
            continue;
        }
        for (k, noisy) in [true, false].into_iter().enumerate() {
            let obs = if noisy {
                noise::inject_noise(
                    &s.syllables,
                    legal,
                    &noise::NoiseOptions {
                        key: 0.03,
                        cognitive: 0.03,
                    },
                    &mut noise::Rng::new(1000 + i as u32),
                )
            } else {
                s.syllables.clone()
            };
            if obs.len() != truth.len() {
                continue;
            }
            let alts: Vec<_> = obs.iter().map(|x| ch.expand(x)).collect();
            let o = DecodeOptions {
                n_best: 4,
                alternatives: Some(&alts),
                ..Default::default()
            };
            let paths = dec.decode(&obs, &o);
            let Some(top) = paths.first() else { continue };
            let out: Vec<char> = top.text().chars().collect();
            for pos in 0..obs.len() {
                // 使用者要開選字視窗的地方：輸出的字錯了（有錯輸入只看打錯的音節）
                if out.get(pos) == Some(&truth[pos]) || (noisy && obs[pos] == s.syllables[pos]) {
                    continue;
                }
                let want = truth[pos].to_string();
                for (r, &rank) in ranks.iter().enumerate() {
                    let items = menu_order(dec, &obs, pos, Some(&alts), Some(top), rank);
                    st[k][r]
                        .0
                        .push(items.iter().position(|f| f.len == 1 && f.word == want));
                }
            }
        }
    }
    for (k, title) in ["有錯輸入、打錯的音節", "沒錯輸入、選錯的字"]
        .iter()
        .enumerate()
    {
        println!("{title}");
        for (r, rank) in ranks.iter().enumerate() {
            println!("  {:<8} {}", format!("{rank:?}"), st[k][r].line());
        }
    }
}

/// 想打的 → 打成的。p＝每個符合的音節打錯的機率
const HABITS: [(&str, &str); 3] = [("ㄟ", "ㄛ"), ("ㄓ", "ㄗ"), ("ˇ", "ˋ")];

fn with_habit(
    syls: &[String],
    legal: &HashSet<String>,
    p: f64,
    rng: &mut noise::Rng,
) -> Vec<String> {
    syls.iter()
        .map(|s| {
            for (a, b) in HABITS {
                let t = s.replacen(a, b, 1);
                if t != *s && legal.contains(&t) && rng.next() < p {
                    return t;
                }
            }
            s.clone()
        })
        .collect()
}

pub fn habit(dec: &Decoder, legal: &HashSet<String>, samples: &[crate::Sample]) {
    let p: f64 = std::env::var("HABIT_P").map_or(0.5, |v| v.parse().unwrap());
    let k: f64 = std::env::var("HABIT_K").map_or(3.0, |v| v.parse().unwrap());
    let samples: Vec<_> = samples
        .iter()
        .filter(|s| s.text.chars().count() == s.syllables.len())
        .collect();
    // 隨機打錯可能多一個、少一個音節：那種句子只算進「沒打錯」
    let typed: Vec<Vec<String>> = samples
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let rng = &mut noise::Rng::new(2000 + i as u32);
            // HABIT_RANDOM=1：沒有固定習慣，打錯照 noise.rs 隨機（學到的改法分散，量學習的副作用）
            if std::env::var("HABIT_RANDOM").is_ok() {
                let o = noise::NoiseOptions {
                    key: 0.03,
                    cognitive: 0.03,
                };
                noise::inject_noise(&s.syllables, legal, &o, rng)
            } else {
                with_habit(&s.syllables, legal, p, rng)
            }
        })
        .collect();
    let dev: Vec<usize> = (0..samples.len()).step_by(2).collect();
    let test: Vec<usize> = (1..samples.len()).step_by(2).collect();
    let acc = |ch: &Channel, input: &dyn Fn(usize) -> Vec<String>| {
        let ok = test
            .iter()
            .filter(|&&i| {
                let obs = input(i);
                let alts: Vec<_> = obs.iter().map(|x| ch.expand(x)).collect();
                let o = DecodeOptions {
                    n_best: 4,
                    alternatives: Some(&alts),
                    ..Default::default()
                };
                dec.decode(&obs, &o).first().map(|p| p.text()) == Some(samples[i].text.clone())
            })
            .count();
        100.0 * ok as f64 / test.len() as f64
    };
    let errs = test
        .iter()
        .filter(|&&i| typed[i] != samples[i].syllables)
        .count();
    let label = if std::env::var("HABIT_RANDOM").is_ok() {
        "隨機".to_string()
    } else {
        format!("{HABITS:?} p={p}")
    };
    println!(
        "習慣 {label} k={k}；test {} 句、其中 {errs} 句有打錯",
        test.len()
    );
    for n in [0, 10, 50, 200, dev.len()] {
        let mut ch = Channel::new(legal.clone(), Default::default());
        ch.learn_k = k;
        if let Ok(v) = std::env::var("HABIT_RATE") {
            ch.learn_rate = v.parse().unwrap();
        }
        let mut learned = 0;
        // 使用者把 dev 前 n 句的打錯都改回來：每個打錯的音節記一次
        for &i in dev[..n.min(dev.len())]
            .iter()
            .filter(|&&i| typed[i].len() == samples[i].syllables.len())
        {
            for t in &samples[i].syllables {
                ch.observe(t);
            }
            for (o, t) in typed[i].iter().zip(&samples[i].syllables) {
                if o != t && ch.learn(o, t) {
                    learned += 1;
                }
            }
        }
        println!(
            "學 {n:>4} 句（{learned:>4} 次）：有習慣 {:.1}%  沒打錯 {:.1}%",
            acc(&ch, &|i| typed[i].clone()),
            acc(&ch, &|i| samples[i].syllables.clone()),
        );
    }
}

fn ms(t: std::time::Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

/// 平均、p50、p95、p99、最大（毫秒）
fn stat(name: &str, v: &[f64]) {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let q = |p: f64| s[((s.len() - 1) as f64 * p) as usize];
    println!(
        "{name}\t平均 {:.4}\tp50 {:.4}\tp95 {:.4}\tp99 {:.4}\t最大 {:.3}\tn={}",
        s.iter().sum::<f64>() / s.len() as f64,
        q(0.5),
        q(0.95),
        q(0.99),
        s[s.len() - 1],
        s.len()
    );
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len() as f64
}

/// 每層耗時。大千逐鍵打 colloquial＋written（音節全合法的句子），設定同 PIME 預設：L3 開、refine 開。
/// 這台機器的 CPU 速度幾分鐘內會差到約 2 倍，分開跑的兩輪不能相減（2026-12-11 實測），
/// 所以每一句輪流跑完下面五種，相減的兩邊在同一句、相隔幾毫秒內量：
/// 1. 鏡像 ImeEngine 每鍵的路徑，refine 開、關各一次：L1 map_key（空槽位）、L2 CompositionBuffer::on_key、
///    音節序列有變時 L3 每個音節 expand（引擎每次解碼都整句展開）、L4/L5 decode_in（增量）。
/// 2. 真的 ImeEngine，學習關：減掉鏡像＝引擎其餘（選字平移、去重、狀態與候選清單）。
/// 3. 真的 ImeEngine，學習開：減掉 2＝X2（U(w) 加成、加進解碼格的詞）；句尾 commit(0) 另計。
/// 4. 真的 PIME 後端（學習開）：每鍵 filterKeyDown＋onKeyDown、句尾 Enter。減掉 3＝協定層。
///    不含 stdin/stdout 管線、PIME DLL 與 PIMELauncher（另一個行程）。
pub fn layers(data: &str, dec: Decoder, legal: &HashSet<String>, samples: &[crate::Sample]) {
    use crate::engine::ImeEngine;
    use crate::keymap::Layout;
    use std::hint::black_box;
    use std::time::Instant;
    let sentences: Vec<Vec<String>> = samples
        .iter()
        .filter(|s| s.syllables.iter().all(|y| legal.contains(y)))
        .map(|s| {
            s.syllables
                .iter()
                .flat_map(|y| Layout::Dachen.syllable_to_key_codes(y))
                .collect()
        })
        .collect();
    let keys: usize = sentences.iter().map(Vec::len).sum();
    println!("{} 句、{keys} 鍵", sentences.len());

    // 載入（檔案在快取裡）
    let t = Instant::now();
    let lm = crate::lm::BackoffLm::load(&format!("{data}/models/lm.bo.bin")).unwrap();
    let t_lm = ms(t);
    let t = Instant::now();
    let lex = crate::lexicon::Lexicon::load(&format!("{data}/processed/lexicon.bin")).unwrap();
    let t_lex = ms(t);
    let t = Instant::now();
    let mut mdec = Decoder::new(lm, lex, 1.0, 0.5);
    let t_dec = ms(t);
    let t = Instant::now();
    let lg = crate::load_legal(data);
    let t_legal = ms(t);
    let t = Instant::now();
    let ch = Channel::new(lg, Default::default());
    let t_ch = ms(t);
    println!(
        "載入\tlm.bo.bin 映射 {t_lm:.2}\tlexicon.bin {t_lex:.2}\tDecoder::new {t_dec:.2}\tsyllables.json {t_legal:.2}\tL3 Channel::new {t_ch:.2} ms"
    );

    let fresh = || {
        let lm = crate::lm::BackoffLm::load(&format!("{data}/models/lm.bo.bin")).unwrap();
        let lex = crate::lexicon::Lexicon::load(&format!("{data}/processed/lexicon.bin")).unwrap();
        Decoder::new(lm, lex, 1.0, 0.5)
    };
    let engine = |dec: Decoder, learn: bool| {
        let mut e = ImeEngine::new(dec, legal.clone(), learn.then(crate::x2::UserAdapter::new));
        e.channel = Some(Channel::new(legal.clone(), Default::default()));
        e
    };
    let mut off = engine(dec, false);
    let mut on = engine(fresh(), true);
    let mut be = crate::pime::bench_backend(data);
    let t = Instant::now();
    crate::pime::bench_press(&mut be, "KeyA"); // 第一鍵載入引擎
    let t_first = ms(t);
    crate::pime::bench_press(&mut be, "Escape");

    // 一句的鏡像：每鍵 [L1, L2, L3, L4/L5]
    let mirror = |dec: &Decoder, ks: &[String], t: &mut [Vec<f64>; 4]| {
        let mut comp = crate::slots::CompositionBuffer::new(legal.clone());
        let mut lat = crate::decode::Lattice::default();
        let mut last = 0;
        for code in ks {
            let s = Instant::now();
            black_box(Layout::Dachen.map_key(code, &[None; 3]));
            t[0].push(ms(s));
            let s = Instant::now();
            comp.on_key(code);
            t[1].push(ms(s));
            let (mut a, mut b) = (0.0, 0.0);
            let seq = comp.sequence();
            if seq.len() != last {
                last = seq.len();
                let s = Instant::now();
                let alts: Vec<_> = seq.iter().map(|x| ch.expand(x)).collect();
                a = ms(s);
                let o = DecodeOptions {
                    n_best: 4,
                    alternatives: Some(&alts),
                    ..Default::default()
                };
                let s = Instant::now();
                black_box(dec.decode_in(&mut lat, seq, &o));
                b = ms(s);
            }
            t[2].push(a);
            t[3].push(b);
        }
    };
    let typing = |e: &mut ImeEngine, ks: &[String], t: &mut Vec<f64>, c: &mut Vec<f64>| {
        for code in ks {
            let s = Instant::now();
            black_box(e.on_key(code, None, false));
            t.push(ms(s));
        }
        let s = Instant::now();
        black_box(e.commit(0));
        c.push(ms(s));
    };

    let mut m_on: [Vec<f64>; 4] = Default::default();
    let mut m_off: [Vec<f64>; 4] = Default::default();
    let (mut k_off, mut c_off, mut k_on, mut c_on, mut k_pime, mut c_pime) =
        (vec![], vec![], vec![], vec![], vec![], vec![]);
    for (round, ks) in std::iter::once(&sentences[0]).chain(&sentences).enumerate() {
        // 第 0 輪暖身（把映射的模型頁讀進來），丟掉
        let warm = round == 0;
        let mut scratch: [Vec<f64>; 4] = Default::default();
        mdec.refine_margin = Some(0.0);
        mirror(&mdec, ks, if warm { &mut scratch } else { &mut m_on });
        mdec.refine_margin = None;
        mirror(&mdec, ks, if warm { &mut scratch } else { &mut m_off });
        let (mut a, mut b) = (vec![], vec![]);
        typing(
            &mut off,
            ks,
            if warm { &mut a } else { &mut k_off },
            if warm { &mut b } else { &mut c_off },
        );
        typing(
            &mut on,
            ks,
            if warm { &mut a } else { &mut k_on },
            if warm { &mut b } else { &mut c_on },
        );
        for code in ks {
            let t = crate::pime::bench_press(&mut be, code);
            if !warm {
                k_pime.push(t);
            }
        }
        let t = crate::pime::bench_press(&mut be, "Enter");
        if !warm {
            c_pime.push(t);
        }
    }

    let decoding: Vec<f64> = m_on[3].iter().copied().filter(|&x| x > 0.0).collect();
    println!("--- 每鍵（L3、L4/L5 沒換音節的鍵記 0）");
    stat("L1 鍵盤映射", &m_on[0]);
    stat("L2 組字", &m_on[1]);
    stat("L3 展開", &m_on[2]);
    stat("L4/L5 解碼（含 refine）", &m_on[3]);
    stat("L4/L5 只算有解碼的鍵", &decoding);
    stat("L4/L5 解碼（refine 關）", &m_off[3]);
    stat("引擎 學習關", &k_off);
    stat("引擎 學習開", &k_on);
    stat("PIME 後端 學習開", &k_pime);
    let parts = mean(&m_on[1]) + mean(&m_on[2]) + mean(&m_on[3]);
    println!("--- 平均拆解（ms／鍵）");
    println!("L1\t{:.4}", mean(&m_on[0]));
    println!("L2（含 L1）\t{:.4}", mean(&m_on[1]));
    println!("L3\t{:.4}", mean(&m_on[2]));
    println!("L4/L5 不含 refine\t{:.4}", mean(&m_off[3]));
    println!("refine\t{:.4}", mean(&m_on[3]) - mean(&m_off[3]));
    println!("引擎其餘\t{:.4}", mean(&k_off) - parts);
    println!("X2\t{:.4}", mean(&k_on) - mean(&k_off));
    println!("協定層\t{:.4}", mean(&k_pime) - mean(&k_on));
    println!(
        "p50 差（沒解碼的鍵）：協定層 {:.4}",
        median(&k_pime) - median(&k_on)
    );
    println!("--- 送出（每句）");
    stat("commit 學習關", &c_off);
    stat("commit 學習開", &c_on);
    stat("PIME Enter", &c_pime);
    println!("第一鍵含載入（PIME）\t{t_first:.2} ms");
    let s = Instant::now();
    let j = on.adapter.as_ref().unwrap().to_json();
    println!("X2 學習檔序列化\t{:.2} ms（{} 位元組）", ms(s), j.len());
}

fn median(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    s[s.len() / 2]
}

/// 冷啟動（2026-12-21）：真的 PIME 後端（L3 開、空學習檔），第一鍵含載入，接著打三句，
/// 印每句第一鍵、其餘鍵總和、最慢一鍵與記憶體。要量檔案不在快取的情形：先用 robocopy /J（不經快取）
/// 把 data 複製一份，ZHUYIN_DATA 指過去；在 main 載入解碼器之前分派，免得先把檔案讀進快取。
pub fn cold(data: &str) {
    use crate::keymap::Layout;
    let mut be = crate::pime::bench_backend(data);
    for (i, s) in crate::load_samples("eval/colloquial.jsonl")
        .iter()
        .take(3)
        .enumerate()
    {
        let keys: Vec<String> = s
            .syllables
            .iter()
            .flat_map(|y| Layout::Dachen.syllable_to_key_codes(y))
            .collect();
        let t: Vec<f64> = keys
            .iter()
            .map(|k| crate::pime::bench_press(&mut be, k))
            .collect();
        let enter = crate::pime::bench_press(&mut be, "Enter");
        println!(
            "句 {i}（{} 鍵）\t第一鍵 {:.1}\t其餘總和 {:.1}\t最慢 {:.1}\tEnter {enter:.1} ms",
            t.len(),
            t[0],
            t[1..].iter().sum::<f64>(),
            t[1..].iter().copied().fold(0.0, f64::max)
        );
        crate::mem(&format!("句 {i} 後"));
    }
}
