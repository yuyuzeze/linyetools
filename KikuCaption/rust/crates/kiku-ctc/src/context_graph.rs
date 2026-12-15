//! Aho-Corasick hotword graph with the semantics of sherpa-onnx `ContextGraph`
//! (`sherpa-onnx/csrc/context-graph.{h,cc}`, non-strict mode as used by its beam searches):
//!
//! * every matched token earns its phrase's score at once, so a partial match can survive pruning;
//! * leaving a partial match through a fail arc refunds what that partial match earned;
//! * completing a phrase keeps the bonus and returns to the root;
//! * [`ContextGraph::finalize`] refunds whatever partial match is still open at the end.

use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone)]
pub struct ContextState {
    pub token: Option<u32>,
    pub token_score: f32,
    pub node_score: f32,
    pub output_score: f32,
    pub is_end: bool,
    next: HashMap<u32, usize>,
    fail: usize,
    output: Option<usize>,
}

impl ContextState {
    fn new(token: Option<u32>, token_score: f32, node_score: f32, output_score: f32, is_end: bool) -> Self {
        Self { token, token_score, node_score, output_score, is_end, next: HashMap::new(), fail: 0, output: None }
    }
}

#[derive(Debug, Clone)]
pub struct ContextGraph {
    nodes: Vec<ContextState>,
}

impl ContextGraph {
    pub const ROOT: usize = 0;

    /// `phrases`: token sequences with their score; `0.0` means `default_score`.
    pub fn new(phrases: &[(Vec<u32>, f32)], default_score: f32) -> Self {
        let mut g = Self { nodes: vec![ContextState::new(None, 0.0, 0.0, 0.0, false)] };
        for (tokens, score) in phrases {
            let score = if *score == 0.0 { default_score } else { *score };
            let mut node = Self::ROOT;
            for (j, &tok) in tokens.iter().enumerate() {
                let last = j + 1 == tokens.len();
                let parent_score = g.nodes[node].node_score;
                node = match g.nodes[node].next.get(&tok).copied() {
                    None => {
                        let n = g.nodes.len();
                        let node_score = parent_score + score;
                        g.nodes.push(ContextState::new(Some(tok), score, node_score, if last { node_score } else { 0.0 }, last));
                        g.nodes[node].next.insert(tok, n);
                        n
                    }
                    Some(n) => {
                        let s = &mut g.nodes[n];
                        s.token_score = s.token_score.max(score);
                        s.node_score = parent_score + s.token_score;
                        s.is_end = s.is_end || last;
                        s.output_score = if s.is_end { s.node_score } else { 0.0 };
                        n
                    }
                };
            }
        }
        g.fill_fail_output();
        g
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.len() == 1
    }

    pub fn state(&self, id: usize) -> &ContextState {
        &self.nodes[id]
    }

    /// Tokens that continue a match from `state`.
    pub fn next_tokens(&self, state: usize) -> impl Iterator<Item = u32> + '_ {
        self.nodes[state].next.keys().copied()
    }

    /// Continuations from `state` with the bonus each would earn.
    pub fn next_with_scores(&self, state: usize) -> impl Iterator<Item = (u32, f32)> + '_ {
        self.nodes[state].next.iter().map(|(&t, &n)| (t, self.nodes[n].token_score))
    }

    fn fill_fail_output(&mut self) {
        let mut queue: VecDeque<usize> = VecDeque::new();
        let root_children: Vec<usize> = self.nodes[Self::ROOT].next.values().copied().collect();
        for c in root_children {
            self.nodes[c].fail = Self::ROOT;
            queue.push_back(c);
        }
        while let Some(cur) = queue.pop_front() {
            let children: Vec<(u32, usize)> = self.nodes[cur].next.iter().map(|(&t, &n)| (t, n)).collect();
            for (tok, child) in children {
                let mut fail = self.nodes[cur].fail;
                if let Some(&n) = self.nodes[fail].next.get(&tok) {
                    fail = n;
                } else {
                    fail = self.nodes[fail].fail;
                    while !self.nodes[fail].next.contains_key(&tok) {
                        fail = self.nodes[fail].fail;
                        if fail == Self::ROOT {
                            break;
                        }
                    }
                    if let Some(&n) = self.nodes[fail].next.get(&tok) {
                        fail = n;
                    }
                }
                self.nodes[child].fail = fail;
                let mut output = Some(fail);
                while let Some(o) = output {
                    if self.nodes[o].is_end {
                        break;
                    }
                    output = if o == Self::ROOT { None } else { Some(self.nodes[o].fail) };
                }
                let output = output.filter(|&o| o != Self::ROOT);
                self.nodes[child].output = output;
                if let Some(o) = output {
                    self.nodes[child].output_score += self.nodes[o].output_score;
                }
                queue.push_back(child);
            }
        }
    }

    /// One emitted token: `(score delta, next state)` (sherpa `ForwardOneStep`, non-strict).
    pub fn forward(&self, state: usize, token: u32) -> (f32, usize) {
        let (node, score) = if let Some(&n) = self.nodes[state].next.get(&token) {
            (n, self.nodes[n].token_score)
        } else {
            let mut node = self.nodes[state].fail;
            while !self.nodes[node].next.contains_key(&token) {
                node = self.nodes[node].fail;
                if node == Self::ROOT {
                    break;
                }
            }
            if let Some(&n) = self.nodes[node].next.get(&token) {
                node = n;
            }
            (node, self.nodes[node].node_score - self.nodes[state].node_score)
        };
        let s = &self.nodes[node];
        if s.output_score != 0.0 {
            let output_score = if s.is_end {
                s.node_score
            } else {
                s.output.map_or(s.node_score, |o| self.nodes[o].node_score)
            };
            return (score + output_score - s.node_score, Self::ROOT);
        }
        (score + s.output_score, node)
    }

    /// Refund of an open partial match: `(score delta, root)`.
    pub fn finalize(&self, state: usize) -> (f32, usize) {
        (-self.nodes[state].node_score, Self::ROOT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walk(g: &ContextGraph, toks: &[u32]) -> (f32, usize) {
        let mut state = ContextGraph::ROOT;
        let mut total = 0.0;
        for &t in toks {
            let (d, s) = g.forward(state, t);
            total += d;
            state = s;
        }
        (total, state)
    }

    #[test]
    fn completed_phrase_keeps_bonus_and_returns_to_root() {
        let g = ContextGraph::new(&[(vec![1, 2, 3], 0.0)], 2.0);
        let (score, state) = walk(&g, &[1, 2, 3]);
        assert_eq!((score, state), (6.0, ContextGraph::ROOT));
    }

    #[test]
    fn abandoned_prefix_is_refunded() {
        let g = ContextGraph::new(&[(vec![1, 2, 3], 0.0)], 2.0);
        let (score, state) = walk(&g, &[1, 2, 9]);
        assert_eq!((score, state), (0.0, ContextGraph::ROOT));
        let (open, state) = walk(&g, &[1, 2]);
        assert_eq!(open, 4.0);
        assert_eq!(open + g.finalize(state).0, 0.0);
    }

    #[test]
    fn fail_arc_moves_to_another_phrase_prefix() {
        // "1 2 4" fails after "1 2" but "2 4" is a phrase: the refund of "1 2" is offset by
        // matching "2 4" through the fail arc.
        let g = ContextGraph::new(&[(vec![1, 2, 3], 0.0), (vec![2, 4], 0.0)], 1.0);
        let (score, state) = walk(&g, &[1, 2, 4]);
        assert_eq!((score, state), (2.0, ContextGraph::ROOT));
    }

    #[test]
    fn per_phrase_scores_and_shared_prefix_take_the_max() {
        let g = ContextGraph::new(&[(vec![5, 6], 1.0), (vec![5, 7], 3.0)], 2.0);
        assert_eq!(walk(&g, &[5, 7]).0, 6.0);
        // the shared first token carries the larger score
        assert_eq!(g.forward(ContextGraph::ROOT, 5).0, 3.0);
        assert_eq!(walk(&g, &[5, 6]).0, 4.0);
    }

    #[test]
    fn unrelated_tokens_cost_nothing() {
        let g = ContextGraph::new(&[(vec![1, 2], 0.0)], 2.0);
        assert_eq!(walk(&g, &[7, 8, 9]), (0.0, ContextGraph::ROOT));
        assert!(!g.is_empty());
        assert!(ContextGraph::new(&[], 2.0).is_empty());
    }
}
