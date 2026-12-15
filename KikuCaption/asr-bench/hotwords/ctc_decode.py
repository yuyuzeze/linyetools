"""CTC greedy and prefix-beam search with a hotword trie on token ids.

The bonus is added per token while a phrase is in progress so the prefix can
survive pruning, and it is kept only when the phrase completes. An abandoned
prefix drops its pending bonus. Score 0 is ordinary prefix beam search.
"""
import numpy as np


class _Node:
    __slots__ = ("next", "end")

    def __init__(self):
        self.next = {}
        self.end = False


def build_trie(sequences):
    root = _Node()
    n = 0
    for seq in sequences:
        if not seq:
            continue
        node = root
        for tok in seq:
            node = node.next.setdefault(int(tok), _Node())
        node.end = True
        n += 1
    return root, n


def _step(node, tok, pending, score, root):
    nxt = node.next.get(tok)
    if nxt is None and node is not root:
        return _step(root, tok, 0.0, score, root)
    if nxt is None:
        return root, 0.0, 0.0
    pending += score
    if nxt.end:
        if nxt.next:
            return nxt, 0.0, pending
        return root, 0.0, pending
    return nxt, pending, 0.0


def load_pieces(path):
    pieces = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\n")
            if not line:
                continue
            sp = line.rfind(" ")
            sym, idx = line[:sp], int(line[sp + 1 :])
            while len(pieces) <= idx:
                pieces.append("")
            pieces[idx] = sym
    blank = pieces.index("<blk>")
    return pieces, blank


def encode_phrases(phrases, pieces):
    """Longest-match token ids. Also adds a leading ▁ variant when that piece exists."""
    table = {}
    for i, p in enumerate(pieces):
        if p in ("<blk>", "<unk>", ""):
            continue
        table.setdefault(p, i)
    ordered = sorted(table.items(), key=lambda kv: len(kv[0]), reverse=True)
    sp = table.get("\u2581")

    def greedy(text):
        ids = []
        i = 0
        while i < len(text):
            hit = None
            for piece, idx in ordered:
                if text.startswith(piece, i):
                    hit = (piece, idx)
                    break
            if hit is None:
                return None
            ids.append(hit[1])
            i += len(hit[0])
        return ids

    seqs = []
    report = []
    for phrase in phrases:
        forms = []
        for form in (phrase, phrase.lower(), phrase.upper()):
            if form not in forms:
                forms.append(form)
        got = []
        for form in forms:
            ids = greedy(form)
            if not ids:
                continue
            variants = [tuple(ids)]
            if sp is not None and ids[0] != sp:
                variants.append(tuple([sp] + ids))
            for v in variants:
                if v not in seqs:
                    seqs.append(v)
                if v not in got:
                    got.append(v)
        report.append({"phrase": phrase, "sequences": [list(s) for s in got]})
    return seqs, report


def ids_to_text(ids, pieces):
    parts = []
    for i in ids:
        tok = pieces[i]
        if tok in ("<blk>",):
            continue
        parts.append(tok.replace("\u2581", " "))
    return "".join(parts).strip()


def greedy(log_probs, blank):
    ids = np.argmax(log_probs, axis=1)
    out = []
    prev = -1
    for i in ids.tolist():
        if i != prev and i != blank:
            out.append(i)
        prev = i
    return out


def _logaddexp(a, b):
    return float(np.logaddexp(a, b))


def prefix_beam(log_probs, blank, beam_size, topk, sequences, hotword_score):
    """log_probs: float array [T, V], already log-softmax."""
    root, _ = build_trie(sequences if hotword_score else [])
    neg = -1e30
    # prefix -> [p_blank, p_nonblank, node, pending, banked]
    beam = {(): [0.0, neg, root, 0.0, 0.0]}
    t_len, vocab = log_probs.shape
    for t in range(t_len):
        row = log_probs[t]
        # Acoustic scores stay raw. The bonus is applied only when choosing
        # which tokens are allowed into the beam, matching sherpa: a hotword
        # continuation below the top-k still has to be visible.
        select = row
        if hotword_score:
            select = row.copy()
            boosted = set()
            for pref, state in beam.items():
                node = state[2]
                boosted.update(node.next)
                if node is not root:
                    boosted.update(root.next)
            for k in boosted:
                if 0 <= k < vocab and k != blank:
                    select[k] += hotword_score
        if topk < vocab:
            pick = np.argpartition(select, -topk)[-topk:]
        else:
            pick = np.arange(vocab)
        choices = [int(i) for i in pick.tolist() if int(i) != blank]
        new = {}
        for pref, (pb, pnb, node, pending, banked) in beam.items():
            total = _logaddexp(pb, pnb)
            slot = new.get(pref)
            if slot is None:
                slot = [neg, neg, node, pending, banked]
                new[pref] = slot
            slot[0] = _logaddexp(slot[0], total + float(row[blank]))
            last = pref[-1] if pref else None
            for k in choices:
                lk = float(row[k])
                if last == k:
                    slot[1] = _logaddexp(slot[1], pnb + lk)
                    emit = pb + lk
                else:
                    emit = total + lk
                nnode, npending, add_bank = _step(node, k, pending, hotword_score, root)
                npref = pref + (k,)
                prev = new.get(npref)
                if prev is None:
                    new[npref] = [neg, emit, nnode, npending, banked + add_bank]
                else:
                    prev[1] = _logaddexp(prev[1], emit)
                    if banked + add_bank + npending > prev[4] + prev[3]:
                        prev[2] = nnode
                        prev[3] = npending
                        prev[4] = banked + add_bank
        ranked = sorted(
            new.items(),
            key=lambda kv: _logaddexp(kv[1][0], kv[1][1]) + kv[1][4] + kv[1][3],
            reverse=True,
        )
        beam = dict(ranked[:beam_size])
    best = max(
        beam.items(),
        key=lambda kv: _logaddexp(kv[1][0], kv[1][1]) + kv[1][4],
    )
    return list(best[0])
