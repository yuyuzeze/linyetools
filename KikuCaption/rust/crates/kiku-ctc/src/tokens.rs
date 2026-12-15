//! `tokens.txt` of a sherpa-onnx CTC export: one `<piece> <id>` per line.

use crate::CtcError;
use std::collections::HashMap;
use std::path::Path;

/// Word-boundary marker of SentencePiece pieces.
pub(crate) const WORD_START: char = '\u{2581}';

#[derive(Debug, Clone)]
pub struct TokenTable {
    pieces: Vec<String>,
    by_piece: HashMap<String, u32>,
    blank: u32,
    max_piece_chars: usize,
}

impl TokenTable {
    pub fn load(path: &Path) -> Result<Self, CtcError> {
        let text = std::fs::read_to_string(path).map_err(|e| CtcError::InvalidTokens {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        Self::parse(&text).map_err(|message| CtcError::InvalidTokens { path: path.to_path_buf(), message })
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let mut pieces: Vec<String> = Vec::new();
        for (n, line) in text.lines().enumerate() {
            if line.is_empty() {
                continue;
            }
            let (piece, id) = line.rsplit_once(' ').ok_or_else(|| format!("line {}: no id", n + 1))?;
            let id: usize = id.trim().parse().map_err(|_| format!("line {}: bad id", n + 1))?;
            if id >= 1 << 20 {
                return Err(format!("line {}: id {id} is too large", n + 1));
            }
            if pieces.len() <= id {
                pieces.resize(id + 1, String::new());
            }
            pieces[id] = piece.to_string();
        }
        let blank = ["<blk>", "<blank>", "<eps>"]
            .iter()
            .find_map(|b| pieces.iter().position(|p| p == b))
            .ok_or("no <blk> token")? as u32;
        let mut by_piece = HashMap::new();
        let mut max_piece_chars = 1;
        for (i, p) in pieces.iter().enumerate() {
            if p.is_empty() || (p.starts_with('<') && p.ends_with('>')) {
                continue;
            }
            by_piece.entry(p.clone()).or_insert(i as u32);
            max_piece_chars = max_piece_chars.max(p.chars().count());
        }
        Ok(Self { pieces, by_piece, blank, max_piece_chars })
    }

    pub fn len(&self) -> usize {
        self.pieces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    pub fn blank(&self) -> u32 {
        self.blank
    }

    pub fn id(&self, piece: &str) -> Option<u32> {
        self.by_piece.get(piece).copied()
    }

    pub(crate) fn max_piece_chars(&self) -> usize {
        self.max_piece_chars
    }

    /// Joins pieces the way sherpa-onnx does for this model: `▁` becomes a space; the caller trims.
    pub fn text(&self, ids: &[u32]) -> String {
        let mut s = String::new();
        for &i in ids {
            if let Some(p) = self.pieces.get(i as usize) {
                if i == self.blank {
                    continue;
                }
                s.extend(p.chars().map(|c| if c == WORD_START { ' ' } else { c }));
            }
        }
        s.trim().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_joins() {
        let t = TokenTable::parse("<unk> 0\n\u{2581}a 1\nb 2\n<blk> 3\n").unwrap();
        assert_eq!((t.len(), t.blank()), (4, 3));
        assert_eq!(t.id("b"), Some(2));
        assert_eq!(t.id("<unk>"), None);
        assert_eq!(t.text(&[1, 2, 3, 1]), "ab a");
    }

    #[test]
    fn rejects_files_without_blank() {
        assert!(TokenTable::parse("a 0\nb 1\n").is_err());
        assert!(TokenTable::parse("a x\n").is_err());
    }

    #[test]
    fn real_table_has_blank_last() {
        let t = TokenTable::parse(include_str!("../tests/fixtures/parakeet_ja_tokens.txt")).unwrap();
        assert_eq!((t.len(), t.blank()), (3073, 3072));
    }
}
