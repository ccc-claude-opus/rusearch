//! 把 rusearch 的 Unicode 分詞接到 Tantivy：索引和查詢用同一套切法。

use crate::tokenize::{Grams, for_each_token};
use tantivy::tokenizer::{Token, TokenStream, Tokenizer};

/// 在 Tantivy 裡註冊的分詞器名稱。
pub const TOKENIZER: &str = "rs";

#[derive(Clone, Copy, Debug)]
pub struct RsTokenizer {
    pub grams: Grams,
}

pub struct RsTokenStream {
    toks: Vec<Token>,
    i: usize,
}

impl Tokenizer for RsTokenizer {
    type TokenStream<'a> = RsTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> RsTokenStream {
        let mut toks = Vec::new();
        for_each_token(text, self.grams, |t, s| {
            toks.push(Token {
                offset_from: s.start,
                offset_to: s.end,
                position: s.pos as usize,
                text: t.to_string(),
                position_length: 1,
            })
        });
        RsTokenStream { toks, i: 0 }
    }
}

impl TokenStream for RsTokenStream {
    fn advance(&mut self) -> bool {
        self.i += 1;
        self.i <= self.toks.len()
    }
    fn token(&self) -> &Token {
        &self.toks[self.i - 1]
    }
    fn token_mut(&mut self) -> &mut Token {
        &mut self.toks[self.i - 1]
    }
}

/// 在索引上註冊分詞器（開索引、建索引都要先做）。
pub fn register(index: &tantivy::Index, grams: Grams) {
    index
        .tokenizers()
        .register(TOKENIZER, RsTokenizer { grams });
}
