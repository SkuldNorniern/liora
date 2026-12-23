use super::token_type::Token;
use std::ops::Index;

const BLOCK: usize = 4096;

/// A script's tokens in blocks. A multi-megabyte script never needs one huge
/// allocation, and growing copies nothing.
///
/// Blocks hold at most `2 * BLOCK` tokens. `starts[i]` is the index of block `i`'s first token.
#[derive(Default)]
pub(crate) struct TokenList {
    blocks: Vec<Vec<Token>>,
    starts: Vec<usize>,
    len: usize,
}

impl TokenList {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn push(&mut self, token: Token) {
        if self.blocks.last().is_none_or(|block| block.len() >= BLOCK) {
            self.starts.push(self.len);
            self.blocks.push(Vec::new());
        }
        if let Some(block) = self.blocks.last_mut() {
            block.push(token);
            self.len += 1;
        }
    }

    /// The block holding token `index`, and the token's place in it.
    fn locate(&self, index: usize) -> (usize, usize) {
        // Blocks are full until a splice moves them, so the guess is right or close.
        let mut block = (index / BLOCK).min(self.starts.len() - 1);
        while self.starts[block] > index {
            block -= 1;
        }
        while self.starts.get(block + 1).is_some_and(|&start| start <= index) {
            block += 1;
        }
        (block, index - self.starts[block])
    }

    pub fn get(&self, index: usize) -> Option<&Token> {
        if index >= self.len {
            return None;
        }
        let (block, offset) = self.locate(index);
        self.blocks[block].get(offset)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Token> {
        self.blocks.iter().flatten()
    }

    pub fn range(&self, start: usize, end: usize) -> impl Iterator<Item = &Token> {
        (start..end.min(self.len)).filter_map(|index| self.get(index))
    }

    /// The first index whose token fails `before`, when the list is ordered by it.
    pub fn partition_point(&self, before: impl Fn(&Token) -> bool) -> usize {
        let block = self.blocks.partition_point(|block| block.last().is_some_and(&before));
        match self.blocks.get(block) {
            Some(tokens) => self.starts[block] + tokens.partition_point(before),
            None => self.len,
        }
    }

    /// Replaces tokens `start..=last` with `fresh`. Only the touched blocks change.
    pub fn replace(&mut self, start: usize, last: usize, fresh: Vec<Token>) {
        if start >= self.len || last < start {
            fresh.into_iter().for_each(|token| self.push(token));
            return;
        }
        let (first_block, first) = self.locate(start);
        let (last_block, end) = self.locate(last.min(self.len - 1));
        let tail = self.blocks[last_block].split_off(end + 1);
        self.blocks.drain(first_block + 1..=last_block);
        let block = &mut self.blocks[first_block];
        block.truncate(first);
        block.extend(fresh);
        block.extend(tail);
        if block.len() > 2 * BLOCK || block.is_empty() {
            let mut rest = std::mem::take(block);
            let mut pieces = Vec::new();
            while rest.len() > BLOCK {
                let next = rest.split_off(BLOCK);
                pieces.push(std::mem::replace(&mut rest, next));
            }
            if !rest.is_empty() {
                pieces.push(rest);
            }
            self.blocks.splice(first_block..=first_block, pieces);
        }
        self.starts.clear();
        self.len = 0;
        for block in &self.blocks {
            self.starts.push(self.len);
            self.len += block.len();
        }
    }
}

impl Index<usize> for TokenList {
    type Output = Token;

    fn index(&self, index: usize) -> &Token {
        self.get(index).expect("token index inside the list")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::Lexer;

    fn list(tokens: &[Token]) -> TokenList {
        let mut out = TokenList::default();
        tokens.iter().cloned().for_each(|token| out.push(token));
        out
    }

    #[test]
    fn tokens_stay_small() {
        assert!(std::mem::size_of::<Token>() <= 72, "{}", std::mem::size_of::<Token>());
    }

    #[test]
    fn replacing_matches_a_plain_vector() {
        let mut plain = Lexer::new("a1 b2 + ".repeat(5000)).tokenize();
        let fresh = Lexer::new("x ".repeat(9000)).tokenize();
        let mut blocks = list(&plain);
        for (start, last, count) in [(10, 12, 1), (4090, 4100, 3), (0, 9000, 9000), (5000, 5000, 0), (0, 4095, 0), (7000, 10000, 2)] {
            plain.splice(start..=last, fresh[..count].to_vec());
            blocks.replace(start, last, fresh[..count].to_vec());
            assert_eq!(blocks.len(), plain.len());
            assert!(blocks.iter().eq(plain.iter()));
            assert!((0..plain.len()).all(|i| blocks[i] == plain[i]));
            assert!(blocks.get(plain.len()).is_none());
        }
        assert!(blocks.range(4000, 4200).eq(plain[4000..4200].iter()));
    }
}
