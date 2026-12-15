"""TDT greedy, greedy logit boost, and a small modified beam on onnx-asr's joint.

This is not sherpa-onnx's decoder. Sherpa's NeMo TDT modified beam search needs
encoder/decoder/joiner ONNX files, and no such export of this Japanese checkpoint
is published. The loop follows onnx-asr 0.13's greedy (blank is <blk>, duration
is argmax of the extra logits, state updates only on non-blank, max 10 tokens
per frame, blank+duration 0 advances one frame).

Hotword scores are added in natural-log space, per token, and kept only when
the phrase completes — the same rule as ctc_decode.py.
"""
import numpy as np

from ctc_decode import _step, build_trie, ids_to_text


def _log_softmax(x):
    m = float(np.max(x))
    e = np.exp(x - m)
    return np.log(e / np.sum(e) + 1e-20).astype(np.float32)


def _full_decode(model, tokens, state, frame):
    """Parent RNNT step: full joint vector, including duration logits."""
    from onnx_asr.models.nemo import NemoConformerRnnt

    return NemoConformerRnnt._decode(model, tokens, state, frame)


def _advance_context(node, tok, pending, banked, score, root, blank):
    if tok == blank or score == 0.0 or root is None:
        return node, pending, banked
    nnode, npending, add = _step(node, tok, pending, score, root)
    return nnode, npending, banked + add


def greedy(model, frames, n_frames, pieces, sequences=(), hotword_score=0.0):
    root, _ = build_trie(sequences if hotword_score else [])
    blank = model._blank_idx
    state = model._create_state()
    tokens = []
    node, pending, banked = root, 0.0, 0.0
    t = 0
    emitted = 0
    limit = model._max_tokens_per_step
    while t < n_frames:
        full, _step_unused, new_state = _full_decode(model, tokens, state, frames[t])
        vocab = model._vocab_size
        tok_logits = np.array(full[:vocab], dtype=np.float32, copy=True)
        dur = int(np.argmax(full[vocab:]))
        if hotword_score and node is not None:
            for k in node.next:
                if 0 <= k < vocab and k != blank:
                    tok_logits[k] += hotword_score
            if node is not root:
                for k in root.next:
                    if 0 <= k < vocab and k != blank:
                        tok_logits[k] += hotword_score
        token = int(np.argmax(tok_logits))
        if token != blank:
            state = new_state
            tokens.append(token)
            node, pending, banked = _advance_context(
                node, token, pending, banked, hotword_score, root, blank)
            emitted += 1
        if dur > 0:
            t += dur
            emitted = 0
        elif token == blank or emitted >= limit:
            t += 1
            emitted = 0
    return ids_to_text(tokens, pieces)


class _Hyp:
    __slots__ = ("tokens", "state", "acoustic", "node", "pending", "banked", "emitted")

    def __init__(self, tokens, state, acoustic, node, pending, banked, emitted):
        self.tokens = tokens
        self.state = state
        self.acoustic = acoustic
        self.node = node
        self.pending = pending
        self.banked = banked
        self.emitted = emitted

    def rank(self):
        return self.acoustic + self.banked + self.pending

    def final(self):
        return self.acoustic + self.banked


def modified_beam(model, frames, n_frames, pieces, sequences=(), hotword_score=0.0,
                  beam_size=4, token_topk=8):
    root, _ = build_trie(sequences if hotword_score else [])
    blank = model._blank_idx
    vocab = model._vocab_size
    limit = model._max_tokens_per_step
    state0 = model._create_state()
    buckets = {0: [_Hyp((), state0, 0.0, root, 0.0, 0.0, 0)]}
    finished = []
    steps = 0
    step_cap = max(1, int(n_frames) * (limit + 2) * beam_size)
    while buckets and steps < step_cap:
        t = min(buckets)
        group = buckets.pop(t)
        if t >= n_frames:
            finished.extend(group)
            continue
        group.sort(key=lambda h: -h.rank())
        # Merge identical histories, keep the better score.
        merged = {}
        for h in group:
            key = (h.tokens, id(h.node), h.emitted)
            old = merged.get(key)
            if old is None or h.rank() > old.rank():
                merged[key] = h
        group = sorted(merged.values(), key=lambda h: -h.rank())[:beam_size]
        for h in group:
            steps += 1
            full, _unused, new_state = _full_decode(model, list(h.tokens), h.state, frames[t])
            tok_log = _log_softmax(np.asarray(full[:vocab], dtype=np.float32))
            dur_log = _log_softmax(np.asarray(full[vocab:], dtype=np.float32))
            # Boost only the candidate list, not the stored acoustic score.
            select = tok_log.copy()
            if hotword_score:
                for src in (h.node, root):
                    for k in src.next:
                        if 0 <= k < vocab and k != blank:
                            select[k] += hotword_score
            order = np.argpartition(select, -token_topk)[-token_topk:]
            cands = {blank}
            for i in order.tolist():
                cands.add(int(i))
            n_dur = dur_log.shape[0]
            for token in cands:
                for d in range(n_dur):
                    acoustic = h.acoustic + float(tok_log[token]) + float(dur_log[d])
                    if token != blank:
                        tokens = h.tokens + (token,)
                        state = new_state
                        node, pending, banked = _advance_context(
                            h.node, token, h.pending, h.banked, hotword_score, root, blank)
                        emitted = h.emitted + 1
                    else:
                        tokens = h.tokens
                        state = h.state
                        node, pending, banked = h.node, h.pending, h.banked
                        emitted = h.emitted
                    if d > 0:
                        nt, emitted = t + d, 0
                    elif token == blank or emitted >= limit:
                        nt, emitted = t + 1, 0
                    else:
                        nt = t
                    hyp = _Hyp(tokens, state, acoustic, node, pending, banked, emitted)
                    bucket = buckets.setdefault(nt, [])
                    bucket.append(hyp)
            # Keep buckets from growing without bound between pops.
            if len(buckets.get(t, ())) > beam_size * 4:
                buckets[t].sort(key=lambda h: -h.rank())
                del buckets[t][beam_size * 4 :]
    if not finished:
        # Ran out of step budget: take whatever is farthest along.
        if not buckets:
            return ""
        finished = max(buckets.values(), key=lambda g: max(h.final() for h in g))
    best = max(finished, key=lambda h: h.final())
    return ids_to_text(best.tokens, pieces)


def logaddexp(a, b):
    return float(np.logaddexp(a, b))
