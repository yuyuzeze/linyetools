//! CTC prefix beam search with a hotword trie (port of asr-bench/hotwords/ctc_decode.py).
use std::collections::HashMap;

const NEG: f64 = -1e30;

#[derive(Default)]
struct Node { next: HashMap<u32, usize>, end: bool }

pub struct Trie { nodes: Vec<Node> }

impl Trie {
    pub fn new(seqs: &[Vec<u32>]) -> Self {
        let mut nodes = vec![Node::default()];
        for s in seqs {
            if s.is_empty() { continue; }
            let mut cur = 0;
            for &t in s {
                cur = match nodes[cur].next.get(&t) {
                    Some(&n) => n,
                    None => { nodes.push(Node::default()); let n = nodes.len() - 1; nodes[cur].next.insert(t, n); n }
                };
            }
            nodes[cur].end = true;
        }
        Self { nodes }
    }
    /// (node, pending, banked_add)
    fn step(&self, node: usize, tok: u32, pending: f64, score: f64) -> (usize, f64, f64) {
        match self.nodes[node].next.get(&tok) {
            None if node != 0 => self.step(0, tok, 0.0, score),
            None => (0, 0.0, 0.0),
            Some(&nx) => {
                let p = pending + score;
                let n = &self.nodes[nx];
                if n.end {
                    if !n.next.is_empty() { (nx, 0.0, p) } else { (0, 0.0, p) }
                } else { (nx, p, 0.0) }
            }
        }
    }
}

fn lae(a: f64, b: f64) -> f64 {
    if a < b { b + (a - b).exp().ln_1p() } else if a == NEG && b == NEG { NEG } else { a + (b - a).exp().ln_1p() }
}

#[derive(Clone)]
struct St { pb: f64, pnb: f64, node: usize, pending: f64, banked: f64, idle: u32 }

/// `lp`: [t, vocab] log-probs (row-major).
pub fn prefix_beam(lp: &[f32], t_len: usize, vocab: usize, blank: u32, beam: usize, topk: usize,
                   trie: &Trie, score: f64, max_idle: u32) -> Vec<u32> {
    let mut cur: Vec<(Vec<u32>, St)> = vec![(vec![], St { pb: 0.0, pnb: NEG, node: 0, pending: 0.0, banked: 0.0, idle: 0 })];
    let mut select = vec![0f32; vocab];
    let mut idx: Vec<u32> = (0..vocab as u32).collect();
    for t in 0..t_len {
        let row = &lp[t * vocab..(t + 1) * vocab];
        select.copy_from_slice(row);
        if score != 0.0 {
            for (_, s) in &cur {
                for &k in trie.nodes[s.node].next.keys() { if k != blank { select[k as usize] = row[k as usize] + score as f32; } }
                if s.node != 0 { for &k in trie.nodes[0].next.keys() { if k != blank { select[k as usize] = row[k as usize] + score as f32; } } }
            }
        }
        let choices: Vec<u32> = if topk < vocab {
            idx.select_nth_unstable_by(topk - 1, |a, b| select[*b as usize].total_cmp(&select[*a as usize]));
            idx[..topk].iter().copied().filter(|&k| k != blank).collect()
        } else { (0..vocab as u32).filter(|&k| k != blank).collect() };
        let mut new: HashMap<Vec<u32>, St> = HashMap::with_capacity(cur.len() * (choices.len() + 1));
        let mut order: Vec<Vec<u32>> = Vec::new();
        let lb = row[blank as usize] as f64;
        for (pref, s) in &cur {
            let total = lae(s.pb, s.pnb);
            let slot = new.entry(pref.clone()).or_insert_with(|| { order.push(pref.clone()); let mut c = St { pb: NEG, pnb: NEG, ..s.clone() }; c.idle += 1; if max_idle > 0 && c.idle > max_idle && c.pending > 0.0 { c.pending = 0.0; c.node = 0; } c });
            slot.pb = lae(slot.pb, total + lb);
            let last = pref.last().copied();
            for &k in &choices {
                let lk = row[k as usize] as f64;
                let emit = if last == Some(k) {
                    let sl = new.get_mut(pref).unwrap();
                    sl.pnb = lae(sl.pnb, s.pnb + lk);
                    s.pb + lk
                } else { total + lk };
                let (nn, np, add) = trie.step(s.node, k, s.pending, score);
                let mut npref = pref.clone(); npref.push(k);
                match new.get_mut(&npref) {
                    None => { order.push(npref.clone()); new.insert(npref, St { pb: NEG, pnb: emit, node: nn, pending: np, banked: s.banked + add, idle: 0 }); }
                    Some(p) => {
                        p.pnb = lae(p.pnb, emit);
                        if s.banked + add + np > p.banked + p.pending { p.node = nn; p.pending = np; p.banked = s.banked + add; p.idle = 0; }
                    }
                }
            }
        }
        let mut ranked: Vec<(Vec<u32>, St)> = order.into_iter().map(|k| { let v = new.remove(&k).unwrap(); (k, v) }).collect();
        ranked.sort_by(|a, b| {
            let sa = lae(a.1.pb, a.1.pnb) + a.1.banked + a.1.pending;
            let sb = lae(b.1.pb, b.1.pnb) + b.1.banked + b.1.pending;
            sb.total_cmp(&sa)
        });
        ranked.truncate(beam);
        cur = ranked;
    }
    cur.into_iter().max_by(|a, b| (lae(a.1.pb, a.1.pnb) + a.1.banked).total_cmp(&(lae(b.1.pb, b.1.pnb) + b.1.banked)))
        .map(|x| x.0).unwrap_or_default()
}

/// Longest-match tokenisation with lower/upper variants and an optional leading "▁" variant.
pub fn encode_phrases(phrases: &[String], pieces: &[String]) -> Vec<Vec<u32>> {
    let mut table: Vec<(&str, u32)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (i, p) in pieces.iter().enumerate() {
        if p.is_empty() || p == "<blk>" || p == "<unk>" { continue; }
        if seen.insert(p.as_str()) { table.push((p.as_str(), i as u32)); }
    }
    table.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));
    let sp = pieces.iter().position(|p| p == "\u{2581}").map(|i| i as u32);
    let greedy = |text: &str| -> Option<Vec<u32>> {
        let mut ids = vec![]; let mut rest = text;
        while !rest.is_empty() {
            let (p, i) = table.iter().find(|(p, _)| rest.starts_with(*p))?;
            ids.push(*i); rest = &rest[p.len()..];
        }
        Some(ids)
    };
    let mut seqs: Vec<Vec<u32>> = vec![];
    for ph in phrases {
        let mut forms = vec![ph.clone()];
        for f in [ph.to_lowercase(), ph.to_uppercase()] { if !forms.contains(&f) { forms.push(f); } }
        for f in forms {
            let Some(ids) = greedy(&f) else { continue };
            if ids.is_empty() { continue; }
            let mut vars = vec![ids.clone()];
            if let Some(s) = sp { if ids[0] != s { let mut v = vec![s]; v.extend(&ids); vars.push(v); } }
            for v in vars { if !seqs.contains(&v) { seqs.push(v); } }
        }
    }
    seqs
}
