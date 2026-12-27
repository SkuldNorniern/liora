use crate::frontend::token_type::Lexeme;
use std::rc::Rc;

use super::html_comments;
use super::token_type::{Token, TokenType};
use super::trie::Trie;
use crate::diagnostics::{Position, Span};

pub struct Lexer<'a> {
    source: Rc<str>,
    position: Position,
    current_char: Option<char>,
    keywords_trie: &'a Trie,
    prev_token_type: Option<TokenType>,
    module: bool,
}

/// The length of a template's substitution: `source` up to the `}` that ends it, past the braces
/// in its strings, comments, regular expressions and nested templates.
pub(crate) fn substitution_len(source: &str) -> usize {
    let bytes = source.as_bytes();
    let mut at = 0;
    let mut depth = 0;
    // Whether an operand came last, so that `/` divides.
    let mut operand = false;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'}' if depth == 0 => return at,
            b'{' => depth += 1,
            b'}' => depth -= 1,
            b'"' | b'\'' => {
                at += 1;
                while bytes.get(at).is_some_and(|b| *b != byte) {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
            }
            b'`' => {
                at += 1;
                while bytes.get(at).is_some_and(|b| *b != b'`') {
                    match bytes[at] {
                        b'\\' => at += 2,
                        b'$' if bytes.get(at + 1) == Some(&b'{') => at += 3 + source.get(at + 2..).map_or(0, substitution_len),
                        _ => at += 1,
                    }
                }
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                while bytes.get(at + 1).is_some_and(|b| *b != b'\n') {
                    at += 1;
                }
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => at += 3 + source.get(at + 2..).and_then(|rest| rest.find("*/")).unwrap_or(source.len()),
            b'/' if !operand => {
                at += 1;
                let mut class = false;
                while bytes.get(at).is_some_and(|b| class || *b != b'/') {
                    match bytes[at] {
                        b'\\' => at += 1,
                        b'[' => class = true,
                        b']' => class = false,
                        _ => {}
                    }
                    at += 1;
                }
            }
            _ => {}
        }
        if !byte.is_ascii_whitespace() {
            let word = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || b >= 0x80;
            operand = word(byte) || matches!(byte, b')' | b']' | b'}' | b'"' | b'\'' | b'`');
            if word(byte) && !bytes.get(at + 1).copied().is_some_and(word) {
                let start = bytes[..at].iter().rposition(|b| !word(*b)).map_or(0, |i| i + 1);
                operand = !matches!(&bytes[start..=at], b"return" | b"typeof" | b"case" | b"in" | b"of" | b"void" | b"delete" | b"await" | b"yield" | b"else" | b"do" | b"new" | b"instanceof" | b"throw");
            }
        }
        at += 1;
    }
    source.len()
}

impl Lexer<'_> {
    pub fn new(source: String) -> Self {
        Self::from_shared(source.into())
    }

    pub(crate) fn from_shared(source: Rc<str>) -> Self {
        let position = Position::start();
        let first_char = source.chars().next();

        let mut lexer = Self {
            source,
            position,
            current_char: first_char,
            keywords_trie: Trie::js_trie(),
            prev_token_type: None,
            module: false,
        };
        lexer.skip_hashbang();
        lexer
    }

    /// Module code has no HTML-like comments.
    pub(crate) fn in_module(mut self) -> Self {
        self.module = true;
        self
    }

    /// A hashbang line is a comment, but only as the first thing of the source.
    fn skip_hashbang(&mut self) {
        if self.source.starts_with("#!") {
            while let Some(ch) = self.current_char {
                if html_comments::is_line_terminator(ch) {
                    break;
                }
                self.advance();
            }
        }
    }

    /// Starts at a place where a token starts.
    pub(crate) fn starting_at(mut self, place: Position) -> Self {
        self.position = place;
        self.current_char = self.char_at(place.byte_offset as usize);
        if place.byte_offset == 0 {
            self.skip_hashbang();
        }
        self
    }

    pub fn position(&self) -> Position {
        self.position
    }

    fn peek(&self) -> Option<char> {
        self.source
            .get(self.position.byte_offset as usize + 1..)
            .and_then(|s| s.chars().next())
    }

    fn advance(&mut self) {
        if let Some(ch) = self.current_char {
            self.position.advance(ch);
            self.current_char = self.char_at(self.position.byte_offset as usize);
        }
    }

    /// The character starting at byte `offset`; ASCII is read without decoding.
    #[inline(always)]
    fn char_at(&self, offset: usize) -> Option<char> {
        let byte = *self.source.as_bytes().get(offset)?;
        if byte < 0x80 {
            Some(byte as char)
        } else {
            self.source.get(offset..)?.chars().next()
        }
    }

    fn skip_whitespace(&mut self) {
        while let Some(ch) = self.current_char {
            if ch.is_whitespace() {
                self.advance();
            } else {
                break;
            }
        }
    }

    fn scan_html_open_comment(&mut self) -> bool {
        if !html_comments::starts_html_open_comment(&self.source, self.position.byte_offset as usize) {
            return false;
        }

        self.advance();
        self.advance();
        self.advance();
        self.advance();

        while let Some(ch) = self.current_char {
            if html_comments::is_line_terminator(ch) {
                break;
            }
            self.advance();
        }
        true
    }

    fn scan_html_close_comment(&mut self) -> bool {
        if !html_comments::starts_html_close_comment(&self.source, self.position.byte_offset as usize) {
            return false;
        }

        if !html_comments::html_close_comment_allowed(&self.source, self.position.byte_offset as usize) {
            return false;
        }

        self.advance();
        self.advance();
        self.advance();

        while let Some(ch) = self.current_char {
            if html_comments::is_line_terminator(ch) {
                break;
            }
            self.advance();
        }
        true
    }

    fn scan_html_comment(&mut self) -> bool {
        !self.module && (self.scan_html_open_comment() || self.scan_html_close_comment())
    }

    /// `IdentifierStartChar`: `$`, `_` or Unicode ID_Start.
    pub(crate) fn is_identifier_start(ch: char) -> bool {
        ch == '_' || ch == '$' || unicode_ident::is_xid_start(ch) || Self::is_other_id_start(ch)
    }

    /// `IdentifierPartChar`: `$`, ZWNJ, ZWJ or Unicode ID_Continue.
    pub(crate) fn is_identifier_part(ch: char) -> bool {
        ch == '$'
            || ch == '\u{200C}'
            || ch == '\u{200D}'
            || unicode_ident::is_xid_continue(ch)
            || Self::is_other_id_start(ch)
            || matches!(ch, '\u{00B7}' | '\u{0387}' | '\u{1369}'..='\u{1371}' | '\u{19DA}')
    }

    /// Other_ID_Start, which ID_Start includes (kept explicit in case the
    /// XID tables leave any of it out).
    fn is_other_id_start(ch: char) -> bool {
        matches!(ch, '\u{1885}' | '\u{1886}' | '\u{2118}' | '\u{212E}' | '\u{309B}' | '\u{309C}')
    }

    fn consume_identifier_escape(&mut self) -> Option<char> {
        let tail = self.source.get(self.position.byte_offset as usize..)?;
        let bytes = tail.as_bytes();
        if bytes.len() < 2 || bytes[0] != b'\\' || bytes[1] != b'u' {
            return None;
        }

        let (decoded, consumed_bytes) = if bytes.get(2) == Some(&b'{') {
            let close_index = tail.get(3..)?.find('}')? + 3;
            let hex = tail.get(3..close_index)?;
            if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            let code_point = u32::from_str_radix(hex, 16).ok()?;
            let decoded = char::from_u32(code_point)?;
            (decoded, close_index + 1)
        } else {
            if bytes.len() < 6 {
                return None;
            }
            let hex = tail.get(2..6)?;
            if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            let code_point = u32::from_str_radix(hex, 16).ok()?;
            let decoded = char::from_u32(code_point)?;
            (decoded, 6)
        };

        let consumed_chars = tail.get(..consumed_bytes)?.chars().count();
        for _ in 0..consumed_chars {
            self.advance();
        }
        Some(decoded)
    }

    fn scan_identifier(&mut self) -> Token {
        let start_pos = self.position;
        let start_byte = self.position.byte_offset as usize;
        // The identifier's text is the source itself unless an escape decodes:
        // only then is it built as an owned string.
        let mut owned: Option<String> = None;
        let mut had_escape = false;

        while let Some(ch) = self.current_char {
            if ch == '\\' {
                let before = self.position.byte_offset as usize;
                if let Some(decoded) = self.consume_identifier_escape() {
                    let at_start = before == start_byte;
                    let text = owned.get_or_insert_with(|| self.source[start_byte..before].to_string());
                    text.push(decoded);
                    had_escape = true;
                    let valid = if at_start { Self::is_identifier_start(decoded) } else { Self::is_identifier_part(decoded) };
                    if !valid {
                        let end = self.position.byte_offset as usize;
                        let raw = self.source[start_byte..end].to_string();
                        return Self::error_token(start_pos, &raw, "an escape in an identifier must name an identifier character");
                    }
                    continue;
                }
                break;
            }
            if Self::is_identifier_part(ch) {
                if let Some(text) = owned.as_mut() {
                    text.push(ch);
                }
                self.advance();
            } else {
                break;
            }
        }

        let end_byte = self.position.byte_offset as usize;
        if end_byte == start_byte && !had_escape {
            // A backslash that starts no valid escape is an error; consume it so
            // scanning moves on instead of re-reading the same position forever.
            let bad = self.current_char.unwrap_or('\\');
            self.advance();
            return Token::new(
                TokenType::Error(Box::new(format!("Unexpected character: {}", bad))),
                bad.to_string(),
                Span::from_text(start_pos, &bad.to_string()),
            );
        }
        let lexeme: Lexeme = match owned {
            Some(text) => Lexeme::Owned(text),
            None => Lexeme::Source {
                text: Rc::clone(&self.source),
                start: start_byte as u32,
                end: end_byte as u32,
            },
        };
        let span = match &lexeme {
            // A source slice ends where the scanner stopped: no need to rescan it.
            Lexeme::Source { .. } => Span::new(start_pos, self.position),
            _ => Span::from_text(start_pos, &lexeme),
        };
        let token_type = if !had_escape && self.keywords_trie.is_keyword(&lexeme) {
            match lexeme.as_str() {
                "break" => TokenType::Break,
                "case" => TokenType::Case,
                "catch" => TokenType::Catch,
                "class" => TokenType::Class,
                "const" => TokenType::Const,
                "continue" => TokenType::Continue,
                "debugger" => TokenType::Debugger,
                "default" => TokenType::Default,
                "delete" => TokenType::Delete,
                "do" => TokenType::Do,
                "else" => TokenType::Else,
                "export" => TokenType::Export,
                "extends" => TokenType::Extends,
                "finally" => TokenType::Finally,
                "for" => TokenType::For,
                "function" => TokenType::Function,
                "if" => TokenType::If,
                "import" => TokenType::Import,
                "in" => TokenType::In,
                "instanceof" => TokenType::Instanceof,
                "of" => TokenType::Of,
                "let" => TokenType::Let,
                "new" => TokenType::New,
                "return" => TokenType::Return,
                "super" => TokenType::Super,
                "switch" => TokenType::Switch,
                "this" => TokenType::This,
                "throw" => TokenType::Throw,
                "try" => TokenType::Try,
                "typeof" => TokenType::Typeof,
                "var" => TokenType::Var,
                "void" => TokenType::Void,
                "while" => TokenType::While,
                "with" => TokenType::With,
                "yield" => TokenType::Yield,
                "async" => TokenType::Async,
                "await" => TokenType::Await,
                "null" => TokenType::Null,
                "true" => TokenType::True,
                "false" => TokenType::False,
                _ => TokenType::Identifier,
            }
        } else {
            TokenType::Identifier
        };

        Token::new(token_type, lexeme, span)
    }

    fn consume_digits_with_separators<F>(
        &mut self,
        lexeme: &mut String,
        raw_for_span: &mut String,
        is_valid: F,
    ) -> Option<String>
    where
        F: Fn(char) -> bool,
    {
        let mut after_digit = false;
        while let Some(ch) = self.current_char {
            if is_valid(ch) {
                lexeme.push(ch);
                raw_for_span.push(ch);
                after_digit = true;
                self.advance();
            } else if ch == '_' {
                let peek_ok = self.peek().is_some_and(&is_valid);
                if !peek_ok || !after_digit {
                    raw_for_span.push(ch);
                    self.advance();
                    while let Some(c) = self.current_char {
                        if c == '_' || is_valid(c) {
                            raw_for_span.push(c);
                            self.advance();
                        } else {
                            break;
                        }
                    }
                    return Some(raw_for_span.clone());
                }
                raw_for_span.push(ch);
                after_digit = false;
                self.advance();
            } else {
                break;
            }
        }
        None
    }

    fn error_token(start: Position, raw: &str, message: &str) -> Token {
        Token::new(TokenType::Error(Box::new(message.to_string())), raw.to_string(), Span::from_text(start, raw))
    }

    /// A numeric literal may not run into an identifier or a digit.
    fn checked_number(&mut self, token: Token) -> Token {
        if !matches!(token.token_type, TokenType::Number | TokenType::BigInt) {
            return token;
        }
        match self.current_char {
            Some(ch) if ch.is_ascii_digit() || ch == '\\' || Self::is_identifier_start(ch) || Self::is_identifier_part(ch) => {
                let start = token.span.start;
                let mut raw = self.source[start.byte_offset as usize..self.position.byte_offset as usize].to_string();
                while let Some(ch) = self.current_char.filter(|c| *c == '\\' || Self::is_identifier_part(*c)) {
                    raw.push(ch);
                    self.advance();
                }
                Self::error_token(start, &raw, "a numeric literal must not be followed by an identifier or a digit")
            }
            _ => token,
        }
    }

    fn scan_number(&mut self) -> Token {
        let token = self.scan_number_unchecked();
        self.checked_number(token)
    }

    fn scan_number_unchecked(&mut self) -> Token {
        let start = self.position;
        let mut lexeme = String::new();
        let mut raw = String::new();
        let mut legacy_octal = false;

        if self.current_char == Some('0') {
            lexeme.push('0');
            raw.push('0');
            self.advance();
            match self.current_char {
                Some(prefix @ ('x' | 'X' | 'b' | 'B' | 'o' | 'O')) => {
                    lexeme.push(prefix);
                    raw.push(prefix);
                    self.advance();
                    let valid = |c: char| match prefix {
                        'x' | 'X' => c.is_ascii_hexdigit(),
                        'b' | 'B' => c == '0' || c == '1',
                        _ => ('0'..='7').contains(&c),
                    };
                    if self.consume_digits_with_separators(&mut lexeme, &mut raw, valid).is_some() {
                        return Self::error_token(start, &raw, "invalid numeric separator");
                    }
                    if lexeme.len() == 2 {
                        return Self::error_token(start, &raw, "a numeric literal needs digits after its prefix");
                    }
                    if self.current_char == Some('n') {
                        raw.push('n');
                        self.advance();
                        return Token::new(TokenType::BigInt, lexeme, Span::from_text(start, &raw));
                    }
                    return Token::new(TokenType::Number, lexeme, Span::from_text(start, &raw));
                }
                Some('_') => {
                    return Self::error_token(start, &raw, "a numeric separator cannot follow a leading zero");
                }
                Some(digit) if digit.is_ascii_digit() => {
                    while let Some(c) = self.current_char.filter(char::is_ascii_digit) {
                        lexeme.push(c);
                        raw.push(c);
                        self.advance();
                    }
                    if self.current_char == Some('_') {
                        return Self::error_token(start, &raw, "numeric separators are not allowed in legacy literals");
                    }
                    legacy_octal = lexeme.bytes().all(|b| b < b'8');
                    if legacy_octal {
                        return Token::new(TokenType::Number, lexeme, Span::from_text(start, &raw));
                    }
                }
                _ => {}
            }
        } else if self.consume_digits_with_separators(&mut lexeme, &mut raw, |c| c.is_ascii_digit()).is_some() {
            return Self::error_token(start, &raw, "invalid numeric separator");
        }

        if self.current_char == Some('n') && !legacy_octal && !(lexeme.len() > 1 && lexeme.starts_with('0')) {
            raw.push('n');
            self.advance();
            return Token::new(TokenType::BigInt, lexeme, Span::from_text(start, &raw));
        }

        if self.current_char == Some('.') {
            lexeme.push('.');
            raw.push('.');
            self.advance();
            if self.consume_digits_with_separators(&mut lexeme, &mut raw, |c| c.is_ascii_digit()).is_some() {
                return Self::error_token(start, &raw, "invalid numeric separator");
            }
        }
        self.scan_exponent(start, lexeme, raw)
    }

    fn scan_exponent(&mut self, start: Position, mut lexeme: String, mut raw: String) -> Token {
        if let Some(e @ ('e' | 'E')) = self.current_char {
            lexeme.push(e);
            raw.push(e);
            self.advance();
            if let Some(sign @ ('+' | '-')) = self.current_char {
                lexeme.push(sign);
                raw.push(sign);
                self.advance();
            }
            let before = lexeme.len();
            if self.consume_digits_with_separators(&mut lexeme, &mut raw, |c| c.is_ascii_digit()).is_some() {
                return Self::error_token(start, &raw, "invalid numeric separator");
            }
            if lexeme.len() == before {
                return Self::error_token(start, &raw, "an exponent needs digits");
            }
        }
        Token::new(TokenType::Number, lexeme, Span::from_text(start, &raw))
    }

    fn scan_decimal_literal(&mut self) -> Token {
        let token = self.scan_leading_dot_literal();
        self.checked_number(token)
    }

    fn scan_leading_dot_literal(&mut self) -> Token {
        let start = self.position;
        let mut lexeme = String::from("0.");
        let mut raw = String::from(".");
        self.advance();
        if self.consume_digits_with_separators(&mut lexeme, &mut raw, |c| c.is_ascii_digit()).is_some() {
            return Self::error_token(start, &raw, "invalid numeric separator");
        }
        self.scan_exponent(start, lexeme, raw)
    }

    fn scan_string(&mut self) -> Token {
        let start_pos = self.position;
        let quote = self.current_char.unwrap();
        let mut lexeme = String::new();
        lexeme.push(quote);
        self.advance();
        let mut problem: Option<&str> = None;

        loop {
            let Some(ch) = self.current_char else {
                problem = Some("unterminated string literal");
                break;
            };
            if ch == quote {
                lexeme.push(ch);
                self.advance();
                break;
            } else if ch == '\\' {
                lexeme.push(ch);
                self.advance();
                let Some(esc) = self.current_char else { continue };
                lexeme.push(esc);
                self.advance();
                match esc {
                    '\r' => {
                        if self.current_char == Some('\n') {
                            lexeme.push('\n');
                            self.advance();
                        }
                    }
                    'x' => {
                        for _ in 0..2 {
                            match self.current_char.filter(char::is_ascii_hexdigit) {
                                Some(h) => {
                                    lexeme.push(h);
                                    self.advance();
                                }
                                None => {
                                    problem = problem.or(Some("invalid hexadecimal escape sequence"));
                                    break;
                                }
                            }
                        }
                    }
                    'u' => {
                        if self.current_char == Some('{') {
                            let rest = &self.source[self.position.byte_offset as usize + 1..];
                            let digits = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
                            let value = rest.bytes().take(digits).fold(0u32, |v, b| v.saturating_mul(16).saturating_add(char::from(b).to_digit(16).unwrap_or(0)));
                            if digits == 0 || rest.as_bytes().get(digits) != Some(&b'}') || value > 0x10FFFF {
                                problem = problem.or(Some("invalid Unicode escape sequence"));
                            }
                        } else {
                            let rest = &self.source.as_bytes()[self.position.byte_offset as usize..];
                            if rest.len() < 4 || !rest[..4].iter().all(u8::is_ascii_hexdigit) {
                                problem = problem.or(Some("invalid Unicode escape sequence"));
                            }
                        }
                    }
                    _ => {}
                }
            } else if matches!(ch, '\n' | '\r') {
                problem = Some("unterminated string literal");
                break;
            } else {
                lexeme.push(ch);
                self.advance();
            }
        }

        let span = Span::from_text(start_pos, &lexeme);
        match problem {
            Some(message) => Token::new(TokenType::Error(Box::new(message.to_string())), lexeme, span),
            None => Token::new(TokenType::String, lexeme, span),
        }
    }

    fn scan_template_literal(&mut self) -> Token {
        let start_pos = self.position;
        let mut lexeme = String::new();
        lexeme.push(self.current_char.unwrap());
        self.advance();

        while let Some(ch) = self.current_char {
            if ch == '`' {
                lexeme.push(ch);
                self.advance();
                break;
            } else if ch == '\\' {
                lexeme.push(ch);
                self.advance();
                if let Some(ch) = self.current_char {
                    lexeme.push(ch);
                    self.advance();
                }
            } else if ch == '$' && self.peek() == Some('{') {
                lexeme.push(ch);
                self.advance();
                lexeme.push(self.current_char.unwrap());
                self.advance();
                let start = self.position.byte_offset as usize;
                let end = start + substitution_len(&self.source[start..]) + 1;
                while let Some(ch) = self.current_char.filter(|_| (self.position.byte_offset as usize) < end) {
                    lexeme.push(ch);
                    self.advance();
                }
            } else {
                lexeme.push(ch);
                self.advance();
            }
        }

        let span = Span::from_text(start_pos, &lexeme);
        Token::new(TokenType::TemplateLiteral, lexeme, span)
    }

    fn prev_could_end_expression(&self) -> bool {
        use TokenType::*;
        matches!(
            self.prev_token_type.as_ref(),
            Some(RightParen)
                | Some(RightBracket)
                | Some(RightBrace)
                | Some(Identifier)
                | Some(Of)
                | Some(Number)
                | Some(BigInt)
                | Some(String)
                | Some(RegExpLiteral(..))
                | Some(True)
                | Some(False)
                | Some(Null)
                | Some(This)
                | Some(TemplateLiteral)
        )
    }

    /// Re-scan with the regexp lexical goal selected by the parser. A closing
    /// brace/paren alone cannot distinguish a statement from an expression.
    /// Re-lexes from a `/` the parser found to start a regular expression:
    /// returns the regex token and the lexer, ready for the tokens after it.
    pub(crate) fn regex_at(source: Rc<str>, start: Position) -> (Token, Self) {
        let mut lexer = Self::from_shared(source);
        lexer.position = start;
        lexer.current_char = lexer.source[start.byte_offset as usize..].chars().next();
        let first = lexer.scan_regex_literal();
        lexer.prev_token_type = Some(first.token_type.clone());
        (first, lexer)
    }

    /// The next token, recording its type as the context for the one after.
    pub(crate) fn next_in_context(&mut self) -> Token {
        let token = self.next_token();
        self.prev_token_type = Some(token.token_type.clone());
        token
    }

    fn scan_regex_literal(&mut self) -> Token {
        let start_pos = self.position;
        self.advance();
        let mut pattern = String::new();
        let mut in_class = false;
        let mut closed = false;
        while let Some(ch) = self.current_char {
            if html_comments::is_line_terminator(ch) {
                break;
            }
            if ch == '\\' {
                pattern.push(ch);
                self.advance();
                match self.current_char {
                    Some(esc) if !html_comments::is_line_terminator(esc) => {
                        pattern.push(esc);
                        self.advance();
                    }
                    _ => break,
                }
            } else if ch == '[' {
                in_class = true;
                pattern.push(ch);
                self.advance();
            } else if ch == ']' {
                in_class = false;
                pattern.push(ch);
                self.advance();
            } else if ch == '/' && !in_class {
                self.advance();
                closed = true;
                break;
            } else {
                pattern.push(ch);
                self.advance();
            }
        }
        if !closed {
            let lexeme = format!("/{pattern}");
            let span = Span::from_text(start_pos, &lexeme);
            return Token::new(TokenType::Error(Box::new("unterminated regular expression literal".to_string())), lexeme, span);
        }
        let mut flags = String::new();
        while let Some(ch) = self.current_char {
            if matches!(ch, 'g' | 'i' | 'm' | 's' | 'u' | 'y' | 'd' | 'v') {
                flags.push(ch);
                self.advance();
            } else {
                break;
            }
        }
        let lexeme = format!("/{}/{}", pattern, flags);
        let span = Span::from_text(start_pos, &lexeme);
        Token::new(TokenType::RegExpLiteral(Box::new((pattern, flags))), lexeme, span)
    }

    fn scan_comment(&mut self) -> bool {
        if self.current_char != Some('/') {
            return false;
        }
        let start_pos = self.position;
        self.advance();

        if self.current_char == Some('/') {
            self.advance();
            while let Some(ch) = self.current_char {
                if html_comments::is_line_terminator(ch) {
                    break;
                }
                self.advance();
            }
            true
        } else if self.current_char == Some('*') {
            self.advance();
            while let Some(ch) = self.current_char {
                if ch == '*' && self.peek() == Some('/') {
                    self.advance();
                    self.advance();
                    break;
                }
                self.advance();
            }
            true
        } else {
            self.position = start_pos;
            self.current_char = Some('/');
            false
        }
    }

    pub fn next_token(&mut self) -> Token {
        self.skip_whitespace();

        if self.current_char.is_none() {
            let span = Span::point(self.position);
            return Token::new(TokenType::Eof, String::new(), span);
        }

        if self.scan_html_comment() {
            return self.next_token();
        }

        if self.scan_comment() {
            return self.next_token();
        }

        let start_pos = self.position;
        let ch = self.current_char.unwrap();

        match ch {
            '(' => {
                self.advance();
                Token::new(
                    TokenType::LeftParen,
                    "(".to_string(),
                    Span::from_text(start_pos, "("),
                )
            }
            ')' => {
                self.advance();
                Token::new(
                    TokenType::RightParen,
                    ")".to_string(),
                    Span::from_text(start_pos, ")"),
                )
            }
            '[' => {
                self.advance();
                Token::new(
                    TokenType::LeftBracket,
                    "[".to_string(),
                    Span::from_text(start_pos, "["),
                )
            }
            ']' => {
                self.advance();
                Token::new(
                    TokenType::RightBracket,
                    "]".to_string(),
                    Span::from_text(start_pos, "]"),
                )
            }
            '{' => {
                self.advance();
                Token::new(
                    TokenType::LeftBrace,
                    "{".to_string(),
                    Span::from_text(start_pos, "{"),
                )
            }
            '}' => {
                self.advance();
                Token::new(
                    TokenType::RightBrace,
                    "}".to_string(),
                    Span::from_text(start_pos, "}"),
                )
            }
            ';' => {
                self.advance();
                Token::new(
                    TokenType::Semicolon,
                    ";".to_string(),
                    Span::from_text(start_pos, ";"),
                )
            }
            ',' => {
                self.advance();
                Token::new(
                    TokenType::Comma,
                    ",".to_string(),
                    Span::from_text(start_pos, ","),
                )
            }
            '.' => {
                if self.peek() == Some('.')
                    && self
                        .source
                        .get(self.position.byte_offset as usize + 2..)
                        .and_then(|s| s.chars().next())
                        == Some('.')
                {
                    self.advance();
                    self.advance();
                    self.advance();
                    Token::new(
                        TokenType::Spread,
                        "...".to_string(),
                        Span::from_text(start_pos, "..."),
                    )
                } else if self.peek().map(|c| c.is_ascii_digit()).unwrap_or(false) {
                    self.scan_decimal_literal()
                } else {
                    self.advance();
                    Token::new(
                        TokenType::Dot,
                        ".".to_string(),
                        Span::from_text(start_pos, "."),
                    )
                }
            }
            '?' if self.source.as_bytes().get(self.position.byte_offset as usize + 1) == Some(&b'.')
                && self.source.as_bytes().get(self.position.byte_offset as usize + 2).is_some_and(u8::is_ascii_digit) => {
                // ?. followed by a digit is a conditional and decimal literal.
                self.advance();
                Token::new(TokenType::Question, "?", Span::from_text(start_pos, "?"))
            }
            '#' => {
                self.advance();
                Token::new(
                    TokenType::Hash,
                    "#".to_string(),
                    Span::from_text(start_pos, "#"),
                )
            }
            '~' => {
                self.advance();
                Token::new(
                    TokenType::BitwiseNot,
                    "~".to_string(),
                    Span::from_text(start_pos, "~"),
                )
            }
            '"' | '\'' => self.scan_string(),
            '`' => self.scan_template_literal(),
            '0'..='9' => self.scan_number(),
            '/' => {
                if let Some((token_type, length)) = self
                    .keywords_trie
                    .find_longest_match(&self.source, self.position.byte_offset as usize)
                {
                    if matches!(token_type, TokenType::DivideAssign) {
                        let lexeme = self.source
                            [self.position.byte_offset as usize..self.position.byte_offset as usize + length]
                            .to_string();
                        let mut end_pos = start_pos;
                        end_pos.advance_by(&lexeme);
                        let span = Span::new(start_pos, end_pos);
                        for _ in 0..length {
                            self.advance();
                        }
                        Token::new(token_type, lexeme, span)
                    } else if self.prev_could_end_expression() {
                        self.advance();
                        Token::new(
                            TokenType::Divide,
                            "/".to_string(),
                            Span::from_text(start_pos, "/"),
                        )
                    } else {
                        self.scan_regex_literal()
                    }
                } else if self.prev_could_end_expression() {
                    self.advance();
                    Token::new(
                        TokenType::Divide,
                        "/".to_string(),
                        Span::from_text(start_pos, "/"),
                    )
                } else {
                    self.scan_regex_literal()
                }
            }
            _ if Self::is_identifier_start(ch) => self.scan_identifier(),
            '\\' if self.peek() == Some('u') => self.scan_identifier(),
            _ => {
                if let Some((token_type, length)) = self
                    .keywords_trie
                    .find_longest_match(&self.source, self.position.byte_offset as usize)
                {
                    let lexeme = self.source
                        [self.position.byte_offset as usize..self.position.byte_offset as usize + length]
                        .to_string();
                    let mut end_pos = start_pos;
                    end_pos.advance_by(&lexeme);
                    let span = Span::new(start_pos, end_pos);
                    for _ in 0..length {
                        self.advance();
                    }
                    Token::new(token_type, lexeme, span)
                } else {
                    self.advance();
                    let span = Span::from_text(start_pos, &ch.to_string());
                    Token::new(
                        TokenType::Error(Box::new(format!("Unexpected character: {}", ch))),
                        ch.to_string(),
                        span,
                    )
                }
            }
        }
    }

    pub fn peek_token(&mut self) -> Token {
        let saved_position = self.position;
        let saved_char = self.current_char;
        let token = self.next_token();
        self.position = saved_position;
        self.current_char = saved_char;
        token
    }

    pub fn tokenize(&mut self) -> Vec<Token> {
        let mut tokens = Vec::new();
        while let Some(token) = self.next_in_stream() {
            tokens.push(token);
        }
        tokens
    }

    /// The next token of a whole-source scan, `None` at the end.
    pub(crate) fn next_in_stream(&mut self) -> Option<Token> {
        let token = self.next_token();
        if token.token_type == TokenType::Eof {
            return None;
        }
        self.prev_token_type = Some(token.token_type.clone());
        Some(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_conditional_is_not_optional_chaining() {
        let mut lexer = Lexer::new("ok?.01:other?.value".into());
        let tokens = lexer.tokenize();
        assert_eq!(tokens[1].token_type, TokenType::Question);
        assert_eq!(tokens[2].token_type, TokenType::Number);
        assert_eq!(tokens[2].lexeme, "0.01");
        assert_eq!(tokens[5].token_type, TokenType::OptionalChaining);
        assert_eq!(crate::driver::Driver::run_to_string(
            "function main() { return true?.01:2; }"
        ).unwrap(), "0.01");
        assert_eq!(crate::driver::Driver::run_to_string(
            "function main() { return false?.01:2; }"
        ).unwrap(), "2");
    }

    #[test]
    fn lexer_keywords() {
        let source = "function var const if else return".to_string();
        let mut lexer = Lexer::new(source);
        let tokens = lexer.tokenize();

        assert_eq!(tokens.len(), 6);
        assert_eq!(tokens[0].token_type, TokenType::Function);
        assert_eq!(tokens[1].token_type, TokenType::Var);
        assert_eq!(tokens[2].token_type, TokenType::Const);
        assert_eq!(tokens[3].token_type, TokenType::If);
        assert_eq!(tokens[4].token_type, TokenType::Else);
        assert_eq!(tokens[5].token_type, TokenType::Return);
    }

    #[test]
    fn lexer_operators() {
        let source = "=== !== == != && || ??".to_string();
        let mut lexer = Lexer::new(source);
        let tokens = lexer.tokenize();

        assert_eq!(tokens.len(), 7);
        assert_eq!(tokens[0].token_type, TokenType::StrictEqual);
        assert_eq!(tokens[1].token_type, TokenType::StrictNotEqual);
        assert_eq!(tokens[2].token_type, TokenType::Equal);
        assert_eq!(tokens[3].token_type, TokenType::NotEqual);
        assert_eq!(tokens[4].token_type, TokenType::LogicalAnd);
        assert_eq!(tokens[5].token_type, TokenType::LogicalOr);
        assert_eq!(tokens[6].token_type, TokenType::NullishCoalescing);
    }

    #[test]
    fn lexer_numbers() {
        assert_eq!(Lexer::new("0x1f.toString()".to_string()).tokenize().len(), Lexer::new("a.toString()".to_string()).tokenize().len());
        let source = "42 3.14 0x10 0b1010 0o755".to_string();
        let mut lexer = Lexer::new(source);
        let tokens = lexer.tokenize();

        assert_eq!(tokens.len(), 5);
        assert_eq!(tokens[0].token_type, TokenType::Number);
        assert_eq!(tokens[1].token_type, TokenType::Number);
        assert_eq!(tokens[2].token_type, TokenType::Number);
        assert_eq!(tokens[3].token_type, TokenType::Number);
        assert_eq!(tokens[4].token_type, TokenType::Number);
    }

    #[test]
    fn lexer_decimal_literal_leading_dot() {
        let source = ".5 .5e2 .123".to_string();
        let mut lexer = Lexer::new(source);
        let tokens = lexer.tokenize();

        assert_eq!(tokens.len(), 3);
        assert_eq!(tokens[0].token_type, TokenType::Number);
        assert_eq!(tokens[0].lexeme, "0.5");
        assert_eq!(tokens[1].token_type, TokenType::Number);
        assert_eq!(tokens[1].lexeme, "0.5e2");
        assert_eq!(tokens[2].token_type, TokenType::Number);
        assert_eq!(tokens[2].lexeme, "0.123");
    }

    #[test]
    fn lexer_numeric_separator_literal() {
        let source = "1_000_000 0x1_0 0b1_0 0o7_7".to_string();
        let mut lexer = Lexer::new(source);
        let tokens = lexer.tokenize();

        assert_eq!(tokens.len(), 4);
        assert_eq!(tokens[0].token_type, TokenType::Number);
        assert_eq!(tokens[0].lexeme, "1000000");
        assert_eq!(tokens[1].token_type, TokenType::Number);
        assert_eq!(tokens[1].lexeme, "0x10");
        assert_eq!(tokens[2].token_type, TokenType::Number);
        assert_eq!(tokens[2].lexeme, "0b10");
        assert_eq!(tokens[3].token_type, TokenType::Number);
        assert_eq!(tokens[3].lexeme, "0o77");
    }

    #[test]
    fn lexer_numeric_separator_invalid_adjacent() {
        let source = "0x0__0".to_string();
        let mut lexer = Lexer::new(source);
        let tokens = lexer.tokenize();

        assert_eq!(tokens.len(), 1);
        assert!(matches!(tokens[0].token_type, TokenType::Error(_)));
        assert_eq!(tokens[0].lexeme, "0x0__0");
    }

    #[test]
    fn lexer_strings() {
        let source = r#""hello" 'world' `template ${value}`"#.to_string();
        let mut lexer = Lexer::new(source);
        let tokens = lexer.tokenize();

        assert_eq!(tokens.len(), 3);
        assert_eq!(tokens[0].token_type, TokenType::String);
        assert_eq!(tokens[1].token_type, TokenType::String);
        assert_eq!(tokens[2].token_type, TokenType::TemplateLiteral);
    }

    #[test]
    fn lexer_complex_expression() {
        let source = "function add(a, b) { return a + b; }".to_string();
        let mut lexer = Lexer::new(source);
        let tokens = lexer.tokenize();

        assert_eq!(tokens.len(), 14);
        assert_eq!(tokens[0].token_type, TokenType::Function);
        assert_eq!(tokens[1].token_type, TokenType::Identifier);
        assert_eq!(tokens[2].token_type, TokenType::LeftParen);
        assert_eq!(tokens[3].token_type, TokenType::Identifier);
        assert_eq!(tokens[4].token_type, TokenType::Comma);
        assert_eq!(tokens[5].token_type, TokenType::Identifier);
        assert_eq!(tokens[6].token_type, TokenType::RightParen);
        assert_eq!(tokens[7].token_type, TokenType::LeftBrace);
        assert_eq!(tokens[8].token_type, TokenType::Return);
        assert_eq!(tokens[9].token_type, TokenType::Identifier);
        assert_eq!(tokens[10].token_type, TokenType::Plus);
        assert_eq!(tokens[11].token_type, TokenType::Identifier);
        assert_eq!(tokens[12].token_type, TokenType::Semicolon);
        assert_eq!(tokens[13].token_type, TokenType::RightBrace);
    }

    #[test]
    fn lexer_regex_flags_d_and_v() {
        let source = "let a = /foo/d; let b = /bar/v;".to_string();
        let mut lexer = Lexer::new(source);
        let tokens = lexer.tokenize();
        let regex_tokens: Vec<_> = tokens
            .iter()
            .filter_map(|token| match &token.token_type {
                TokenType::RegExpLiteral(parts) => {
                    let (pattern, flags) = &**parts;
                    Some((pattern.clone(), flags.clone()))
                }
                _ => None,
            })
            .collect();

        assert_eq!(regex_tokens.len(), 2);
        assert_eq!(regex_tokens[0], ("foo".to_string(), "d".to_string()));
        assert_eq!(regex_tokens[1], ("bar".to_string(), "v".to_string()));
    }

    #[test]
    fn lexer_identifier_unicode_escape_after_dot() {
        let source = "groups.\\u03C0".to_string();
        let mut lexer = Lexer::new(source);
        let tokens = lexer.tokenize();

        assert_eq!(tokens.len(), 3);
        assert_eq!(tokens[0].token_type, TokenType::Identifier);
        assert_eq!(tokens[0].lexeme, "groups");
        assert_eq!(tokens[1].token_type, TokenType::Dot);
        assert_eq!(tokens[2].token_type, TokenType::Identifier);
        assert_eq!(tokens[2].lexeme, "π");
    }

    #[test]
    fn lexer_position_tracking() {
        let source = "function\n  test".to_string();
        let mut lexer = Lexer::new(source);
        let tokens = lexer.tokenize();

        assert_eq!(tokens[0].span.start.line, 1);
        assert_eq!(tokens[1].span.start.line, 2);
    }

    fn parses(source: &str) -> bool {
        crate::frontend::Parser::new(source).parse().is_ok()
    }

    #[test]
    fn malformed_numeric_literals_are_errors() {
        for source in [
            "3in []", "0x", "0b", "0o8", "0b2", "1_", "1__0", "0_1", "00_0", "08_1", "1._0", "0x_1", "1e", "1e+", "1e_1",
            "01n", "1.5n", "1e3n", "1N", "07.5", "0b1_", "3a", "3\\u0061",
        ] {
            assert!(!parses(source), "{source}");
        }
        for source in ["0n", "0x1_fn", "1_000n", "08.5", "09", "07", "1.", ".5e-3", "0.0_1", "1e1_0", "0b1_0", "0o7_7", "5..toString()", "07.toString()"] {
            assert!(parses(source), "{source}");
        }
    }

    #[test]
    fn string_literals_check_their_escapes_and_terminators() {
        for source in ["'\\x1'", "'\\xg0'", "'\\u12'", "'\\u{}'", "'\\u{110000}'", "'\\u{12'", "'abc", "'a\nb'", "'a\rb'"] {
            assert!(!parses(source), "{source}");
        }
        for source in ["'\\x41'", "'\\u{10FFFF}'", "'\\u{0000000041}'", "'a\u{2028}b'", "'a\\\r\nb'", "'a\\\u{2029}b'"] {
            assert!(parses(source), "{source}");
        }
    }

    #[test]
    fn regular_expression_literals_end_on_their_own_line() {
        for source in ["/a\nb/", "/a\rb/", "/a\u{2028}b/", "/[\n]/", "/a\\\nb/", "/abc"] {
            assert!(!parses(source), "{source}");
        }
        assert!(parses("/a[/]b/g"));
    }
}
