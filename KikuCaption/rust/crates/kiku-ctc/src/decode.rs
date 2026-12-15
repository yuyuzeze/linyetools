//! CTC decoding over `[frames, vocab]` log-probabilities (row-major).

use crate::ContextGraph;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

const NEG: f64 = -1e30;

/// Greedy decoding: argmax per frame, repeats merged, blanks dropped (sherpa-onnx
/// `OfflineCtcGreedySearchDecoder`).
pub fn greedy(log_probs: &[f32], frames: usize, vocab: usize, blank: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut prev = u32::MAX;
    for row in log_probs.chunks_exact(vocab).take(frames) {
        let mut best = 0usize;
        for (k, v) in row.iter().enumerate().skip(1) {
            if *v > row[best] {
                best = k;
            }
        }
        let y = best as u32;
        if y != blank && y != prev {
            out.push(y);
        }
        prev = y;
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeamOptions {
    /// Prefixes kept per frame.
    pub beam: usize,
    /// Tokens tried per frame (by acoustic score plus hotword boost).
    pub top_k: usize,
    /// An unfinished hotword prefix that makes no progress for more than this many output frames
    /// (80 ms each) loses its provisional bonus. Without it, such prefixes can fill the beam with
    /// blank-only continuations and swallow the rest of the segment. `0` disables the guard.
    pub max_idle_frames: u32,
    /// Extra hypotheses kept per frame, ranked as if open hotword prefixes were refunded (the
    /// "fallback paths" of sherpa-onnx PR #4193). They keep the natural continuation alive while
    /// biased prefixes that never complete hold the main beam. `0` disables them.
    pub fallback_paths: usize,
}

impl Default for BeamOptions {
    fn default() -> Self {
        Self { beam: 32, top_k: 60, max_idle_frames: 3, fallback_paths: 8 }
    }
}

#[derive(Clone)]
struct Hyp {
    pb: f64,
    pnb: f64,
    ctx_score: f64,
    ctx_state: usize,
    idle: u32,
}

impl Hyp {
    fn total(&self) -> f64 {
        log_add(self.pb, self.pnb)
    }
}

fn log_add(a: f64, b: f64) -> f64 {
    if a <= NEG && b <= NEG {
        NEG
    } else if a < b {
        b + (a - b).exp().ln_1p()
    } else {
        a + (b - a).exp().ln_1p()
    }
}

/// CTC prefix beam search with optional hotword biasing.
///
/// Acoustic scores stay raw; the graph's bonus is carried per hypothesis (`ctx_score`) and used
/// for ranking. A token that continues a hotword is boosted when choosing the per-frame top-k so
/// it can enter the beam at all. The best hypothesis is chosen after refunding open partial
/// matches ([`ContextGraph::finalize`]).
pub fn prefix_beam_search(
    log_probs: &[f32],
    frames: usize,
    vocab: usize,
    blank: u32,
    graph: Option<&ContextGraph>,
    opts: &BeamOptions,
) -> Vec<u32> {
    let graph = graph.filter(|g| !g.is_empty());
    let beam_size = opts.beam.max(1);
    let top_k = opts.top_k.clamp(1, vocab);
    let mut cur: Vec<Entry> = vec![Entry {
        prefix: Vec::new(),
        hash: EMPTY_HASH,
        hyp: Hyp { pb: 0.0, pnb: NEG, ctx_score: 0.0, ctx_state: ContextGraph::ROOT, idle: 0 },
    }];
    let mut select = vec![0f32; vocab];
    let mut idx: Vec<u32> = (0..vocab as u32).collect();
    let mut boosted: Vec<(u32, f32)> = Vec::new();
    let mut cands: Vec<Cand> = Vec::new();
    let mut index: HashMap<u64, usize, BuildHasherDefault<PassThrough>> = HashMap::default();
    let mut collided: Vec<usize> = Vec::new();
    let mut scores: Vec<f64> = Vec::new();
    for row in log_probs.chunks_exact(vocab).take(frames) {
        select.copy_from_slice(row);
        if let Some(g) = graph {
            boosted.clear();
            let mut root_added = false;
            for e in &cur {
                boosted.extend(g.next_with_scores(e.hyp.ctx_state));
                if e.hyp.ctx_state != ContextGraph::ROOT && !root_added {
                    boosted.extend(g.next_with_scores(ContextGraph::ROOT));
                    root_added = true;
                }
            }
            for &(k, bonus) in &boosted {
                if k != blank && (k as usize) < vocab {
                    let v = &mut select[k as usize];
                    *v = v.max(row[k as usize] + bonus);
                }
            }
        }
        let choices: Vec<u32> = if top_k < vocab {
            idx.select_nth_unstable_by(top_k - 1, |a, b| select[*b as usize].total_cmp(&select[*a as usize]));
            idx[..top_k].iter().copied().filter(|&k| k != blank).collect()
        } else {
            (0..vocab as u32).filter(|&k| k != blank).collect()
        };
        let lb = f64::from(row[blank as usize]);
        // Candidates are (parent, optional extra token); prefixes are only built for survivors.
        cands.clear();
        index.clear();
        collided.clear();
        for (pi, e) in cur.iter().enumerate() {
            let h = &e.hyp;
            let total = h.total();
            // Same prefix: blank, or a repeat of the last token without a blank in between.
            let same = find_or_insert(&mut cands, &mut index, &mut collided, &cur, pi, None, e.hash, || {
                let mut s = Hyp { pb: NEG, pnb: NEG, ..h.clone() };
                s.idle += 1;
                if let Some(g) = graph
                    && opts.max_idle_frames > 0
                    && s.idle > opts.max_idle_frames
                    && s.ctx_state != ContextGraph::ROOT
                {
                    let (refund, root) = g.finalize(s.ctx_state);
                    s.ctx_score += f64::from(refund);
                    s.ctx_state = root;
                }
                s
            });
            cands[same].hyp.pb = log_add(cands[same].hyp.pb, total + lb);
            let last = e.prefix.last().copied();
            for &k in &choices {
                let lk = f64::from(row[k as usize]);
                let emit = if last == Some(k) {
                    cands[same].hyp.pnb = log_add(cands[same].hyp.pnb, h.pnb + lk);
                    h.pb + lk
                } else {
                    total + lk
                };
                let (delta, state) = match graph {
                    Some(g) => {
                        let (d, s) = g.forward(h.ctx_state, k);
                        (f64::from(d), s)
                    }
                    None => (0.0, ContextGraph::ROOT),
                };
                let ctx_score = h.ctx_score + delta;
                let fresh = Hyp { pb: NEG, pnb: emit, ctx_score, ctx_state: state, idle: 0 };
                let mut inserted = false;
                let at = find_or_insert(&mut cands, &mut index, &mut collided, &cur, pi, Some(k), mix(e.hash, k), || {
                    inserted = true;
                    fresh
                });
                if !inserted {
                    let c = &mut cands[at].hyp;
                    c.pnb = log_add(c.pnb, emit);
                    if ctx_score > c.ctx_score {
                        c.ctx_score = ctx_score;
                        c.ctx_state = state;
                        c.idle = 0;
                    }
                }
            }
        }
        // Scores are computed once: log_add in a sort comparator dominates the run time otherwise.
        scores.clear();
        scores.extend(cands.iter().map(|c| c.hyp.total() + c.hyp.ctx_score));
        let mut ranked: Vec<usize> = (0..cands.len()).collect();
        ranked.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
        if let Some(g) = graph
            && opts.fallback_paths > 0
            && ranked.len() > beam_size
        {
            let mut rest = ranked.split_off(beam_size);
            let refunded = |i: usize| scores[i] + f64::from(g.finalize(cands[i].hyp.ctx_state).0);
            rest.sort_by(|&a, &b| refunded(b).total_cmp(&refunded(a)));
            // Only worth keeping when it beats the weakest refunded score already in the beam.
            let floor = ranked.iter().map(|&i| refunded(i)).fold(f64::INFINITY, f64::min);
            ranked.extend(rest.into_iter().take(opts.fallback_paths).filter(|&i| refunded(i) > floor));
        } else {
            ranked.truncate(beam_size);
        }
        cur = ranked
            .into_iter()
            .map(|i| {
                let c = &cands[i];
                let parent = &cur[c.parent];
                let mut prefix = Vec::with_capacity(parent.prefix.len() + 1);
                prefix.extend_from_slice(&parent.prefix);
                prefix.extend(c.tok);
                Entry { prefix, hash: c.hash, hyp: c.hyp.clone() }
            })
            .collect();
    }
    let final_score = |h: &Hyp| {
        let refund = graph.map_or(0.0, |g| f64::from(g.finalize(h.ctx_state).0));
        h.total() + h.ctx_score + refund
    };
    cur.into_iter()
        .max_by(|a, b| final_score(&a.hyp).total_cmp(&final_score(&b.hyp)))
        .map(|e| e.prefix)
        .unwrap_or_default()
}

struct Entry {
    prefix: Vec<u32>,
    hash: u64,
    hyp: Hyp,
}

struct Cand {
    parent: usize,
    tok: Option<u32>,
    hash: u64,
    hyp: Hyp,
}

const EMPTY_HASH: u64 = 0x243F_6A88_85A3_08D3;

/// Rolling prefix hash: `hash(prefix ++ [k])` from `hash(prefix)`.
fn mix(h: u64, k: u32) -> u64 {
    let x = (h ^ u64::from(k).wrapping_add(0x9E37_79B9_7F4A_7C15)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let x = (x ^ (x >> 31)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 29)
}

fn same_prefix(cur: &[Entry], a: (usize, Option<u32>), b: (usize, Option<u32>)) -> bool {
    let (pa, pb) = (&cur[a.0].prefix, &cur[b.0].prefix);
    if pa.len() + usize::from(a.1.is_some()) != pb.len() + usize::from(b.1.is_some()) {
        return false;
    }
    pa.iter().copied().chain(a.1).eq(pb.iter().copied().chain(b.1))
}

/// Index of the candidate for prefix `cur[parent] ++ tok`, inserting `make()` when it is new.
#[allow(clippy::too_many_arguments)]
fn find_or_insert(
    cands: &mut Vec<Cand>,
    index: &mut HashMap<u64, usize, BuildHasherDefault<PassThrough>>,
    collided: &mut Vec<usize>,
    cur: &[Entry],
    parent: usize,
    tok: Option<u32>,
    hash: u64,
    make: impl FnOnce() -> Hyp,
) -> usize {
    let probe = |i: usize, cands: &[Cand]| cands[i].hash == hash && same_prefix(cur, (cands[i].parent, cands[i].tok), (parent, tok));
    match index.get(&hash) {
        Some(&i) if probe(i, cands) => return i,
        Some(_) => {
            if let Some(&i) = collided.iter().find(|&&i| probe(i, cands)) {
                return i;
            }
            collided.push(cands.len());
        }
        None => {
            index.insert(hash, cands.len());
        }
    }
    cands.push(Cand { parent, tok, hash, hyp: make() });
    cands.len() - 1
}

/// The keys are already well-mixed hashes.
#[derive(Default)]
struct PassThrough(u64);

impl Hasher for PassThrough {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 << 8) | u64::from(b);
        }
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = v;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TokenTable, encode_hotwords, parse_hotword};

    const BLANK: u32 = 3;

    /// Rows of (token, logp) with everything else very unlikely.
    fn frames(rows: &[&[(u32, f32)]]) -> Vec<f32> {
        let mut out = Vec::new();
        for row in rows {
            let mut r = vec![-20.0f32; 4];
            for &(t, p) in *row {
                r[t as usize] = p;
            }
            out.extend(r);
        }
        out
    }

    #[test]
    fn greedy_merges_repeats_and_drops_blanks() {
        let lp = frames(&[&[(1, -0.1)], &[(1, -0.1)], &[(BLANK, -0.1)], &[(1, -0.1)], &[(2, -0.1)]]);
        assert_eq!(greedy(&lp, 5, 4, BLANK), vec![1, 1, 2]);
        // decoding stops at `frames`
        assert_eq!(greedy(&lp, 2, 4, BLANK), vec![1]);
    }

    #[test]
    fn beam_without_hotwords_agrees_with_greedy_on_a_clear_path() {
        let lp = frames(&[&[(0, -0.05)], &[(BLANK, -0.05)], &[(2, -0.05)], &[(2, -0.05)], &[(BLANK, -0.05)]]);
        let opts = BeamOptions { beam: 4, top_k: 4, ..BeamOptions::default() };
        assert_eq!(prefix_beam_search(&lp, 5, 4, BLANK, None, &opts), greedy(&lp, 5, 4, BLANK));
    }

    #[test]
    fn hotword_flips_a_close_call_and_unrelated_terms_do_not() {
        // token 1 is slightly more likely than token 2 on the middle frame
        let lp = frames(&[
            &[(BLANK, -0.05)],
            &[(1, -0.6), (2, -1.2), (BLANK, -2.5)],
            &[(BLANK, -0.05)],
        ]);
        let opts = BeamOptions { beam: 8, top_k: 4, ..BeamOptions::default() };
        assert_eq!(prefix_beam_search(&lp, 3, 4, BLANK, None, &opts), vec![1]);
        let g = ContextGraph::new(&[(vec![2], 0.0)], 3.0);
        assert_eq!(prefix_beam_search(&lp, 3, 4, BLANK, Some(&g), &opts), vec![2]);
        let unrelated = ContextGraph::new(&[(vec![0, 0], 0.0)], 3.0);
        assert_eq!(prefix_beam_search(&lp, 3, 4, BLANK, Some(&unrelated), &opts), vec![1]);
    }

    #[test]
    fn unfinished_prefix_never_wins_without_completion() {
        // "2 0" is the hotword; only "2" is heard, then clear other speech
        let lp = frames(&[&[(2, -0.1)], &[(BLANK, -0.1)], &[(1, -0.1)], &[(BLANK, -0.1)]]);
        let g = ContextGraph::new(&[(vec![2, 0], 0.0)], 3.0);
        let opts = BeamOptions { beam: 8, top_k: 4, ..BeamOptions::default() };
        assert_eq!(prefix_beam_search(&lp, 4, 4, BLANK, Some(&g), &opts), vec![2, 1]);
    }

    /// Real log-probs (top 80 per frame) of two segments of the 5-minute podcast bench, from the
    /// int8 Parakeet CTC export; see `tests/fixtures/make_fixtures.py`.
    fn sparse_fixture(bytes: &[u8]) -> (Vec<f32>, usize, usize) {
        let u = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
        let (frames, vocab, k) = (u(0), u(4), u(8));
        let mut lp = vec![0f32; frames * vocab];
        let mut off = 12;
        for f in 0..frames {
            let row = &mut lp[f * vocab..(f + 1) * vocab];
            let mut kept = Vec::with_capacity(k);
            for _ in 0..k {
                let id = u16::from_le_bytes([bytes[off], bytes[off + 1]]) as usize;
                let v = f32::from_le_bytes(bytes[off + 2..off + 6].try_into().unwrap());
                kept.push((id, v));
                off += 6;
            }
            let floor = kept.iter().map(|x| x.1).fold(f32::INFINITY, f32::min) - 10.0;
            row.fill(floor);
            for (id, v) in kept {
                row[id] = v;
            }
        }
        (lp, frames, vocab)
    }

    const PODCAST_TERMS: &[&str] = &[
        "今井智章", "エグジット", "GitHub", "マックアドレス", "CVS", "ライト", "バリバリ", "ポインター",
        "ヘッダー", "DNA", "深掘りFM", "コピーペースト",
    ];
    const UNRELATED_TERMS: &[&str] =
        &["帳票", "帳票ID", "様式", "CSV", "OCR", "新幹線", "富士山", "歌舞伎座", "奈良の大仏", "量子もつれ"];

    fn graph(table: &TokenTable, terms: &[&str]) -> ContextGraph {
        let entries: Vec<_> = terms.iter().filter_map(|t| parse_hotword(t)).collect();
        ContextGraph::new(&encode_hotwords(&entries, table).0, 3.0)
    }

    fn table() -> TokenTable {
        TokenTable::parse(include_str!("../tests/fixtures/parakeet_ja_tokens.txt")).unwrap()
    }

    #[test]
    fn regression_unfinished_prefix_must_not_swallow_the_sentence() {
        // Segment 7: "…ます今井さんって会社員に入られる前って…". "今井" opens 今井智章 but the speaker
        // goes on with さん. Without the guard, blank-only continuations of "…今井" keep the
        // provisional bonus, fill the beam and the rest of the segment is lost.
        let t = table();
        let (lp, frames, vocab) = sparse_fixture(include_bytes!("../tests/fixtures/seg7_top80.bin"));
        let g = graph(&t, PODCAST_TERMS);
        let plain = t.text(&prefix_beam_search(&lp, frames, vocab, t.blank(), None, &BeamOptions::default()));
        let unguarded = BeamOptions { max_idle_frames: 0, fallback_paths: 0, ..BeamOptions::default() };
        let swallowed = t.text(&prefix_beam_search(&lp, frames, vocab, t.blank(), Some(&g), &unguarded));
        let guarded = t.text(&prefix_beam_search(&lp, frames, vocab, t.blank(), Some(&g), &BeamOptions::default()));
        let chars = |s: &str| s.chars().count();
        assert!(
            swallowed.ends_with("今井") && chars(&swallowed) + 15 < chars(&plain),
            "fixture no longer shows the failure: {swallowed}"
        );
        assert!(chars(&guarded) * 10 >= chars(&plain) * 9, "guard lost text: {guarded} vs {plain}");
        assert!(guarded.contains("今井さん"), "{guarded}");
    }

    #[test]
    fn negative_control_unrelated_terms_leave_the_text_alone() {
        let t = table();
        for fixture in [&include_bytes!("../tests/fixtures/seg7_top80.bin")[..], &include_bytes!("../tests/fixtures/seg1_top80.bin")[..]] {
            let (lp, frames, vocab) = sparse_fixture(fixture);
            let g = graph(&t, UNRELATED_TERMS);
            let plain = prefix_beam_search(&lp, frames, vocab, t.blank(), None, &BeamOptions::default());
            let biased = prefix_beam_search(&lp, frames, vocab, t.blank(), Some(&g), &BeamOptions::default());
            assert_eq!(t.text(&biased), t.text(&plain));
        }
    }

    #[test]
    fn golden_hotword_decode_of_segment_1() {
        // Segment 1 is "今井智章と申します". Greedy hears 今井智晃; the hotword spells it.
        let t = table();
        let (lp, frames, vocab) = sparse_fixture(include_bytes!("../tests/fixtures/seg1_top80.bin"));
        let g = graph(&t, PODCAST_TERMS);
        let plain = t.text(&greedy(&lp, frames, vocab, t.blank()));
        let biased = t.text(&prefix_beam_search(&lp, frames, vocab, t.blank(), Some(&g), &BeamOptions::default()));
        assert!(plain.contains("今井智晃"), "{plain}");
        assert!(biased.contains("今井智章"), "{biased}");
        assert!(biased.ends_with("と申します"), "{biased}");
    }
}
